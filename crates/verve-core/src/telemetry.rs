//! Reference-counted on-demand [`TelemetryHub`] and RAII [`TelemetryLease`].

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use verve_kernel::{
    ClosedConnectionInfo, ConnectionInfo, LogEntry, ProxyKernel, TelemetryEvent, TelemetryKind,
};

use crate::connection_stats::{ConnectionAggregator, ConnectionStatsSnapshot};
use crate::snapshot::{DomainKind, SnapshotStore};

/// Default bounded capacity for [`crate::TelemetrySlice::traffic_history`].
pub const DEFAULT_TRAFFIC_HISTORY_CAPACITY: usize = 300;

/// Default bounded capacity for [`crate::ActivitySlice::logs`].
pub const DEFAULT_LOG_CAPACITY: usize = 1000;

/// Default bounded capacity for [`crate::ActivitySlice::closed_connections`].
pub const DEFAULT_CLOSED_CONNECTIONS_CAPACITY: usize = 200;

const INITIAL_RETRY_BACKOFF: Duration = Duration::from_millis(250);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(2);
const IDLE_RETRY_BACKOFF: Duration = Duration::from_secs(5);
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(2);
const LOG_BATCH_FLUSH_INTERVAL: Duration = Duration::from_millis(60);
const LOG_BATCH_MAX_SIZE: usize = 128;
/// Lower bound on inter-frame interval when computing per-connection BPS so back-to-back
/// reconnect frames do not synthesize multi-GB/s spikes.
const MIN_BPS_ELAPSED_SECS: f64 = 0.05;
/// Upper bound on inter-frame interval when computing per-connection BPS so OS sleep/hibernate
/// clock jumps do not distort instantaneous speed readings.
const MAX_BPS_ELAPSED_SECS: f64 = 10.0;

trait LeaseReleaser: Send + Sync {
    fn release(&self, kind: TelemetryKind);
}

/// RAII lease keeping a [`TelemetryKind`] stream active while held.
///
/// Dropping the last lease for a given [`TelemetryKind`] cancels the underlying
/// background stream task and closes its WebSocket connection. When the last
/// [`TelemetryKind::Connections`] lease drops, transient active connections are
/// cleared from [`crate::ActivitySlice::connections`] so large connection tables
/// are not pinned in memory while idle.
pub struct TelemetryLease {
    kind: TelemetryKind,
    releaser: Arc<dyn LeaseReleaser>,
}

impl std::fmt::Debug for TelemetryLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelemetryLease")
            .field("kind", &self.kind)
            .finish()
    }
}

impl TelemetryLease {
    /// Returns the [`TelemetryKind`] kept alive by this lease.
    pub fn kind(&self) -> TelemetryKind {
        self.kind
    }
}

impl Drop for TelemetryLease {
    fn drop(&mut self) {
        self.releaser.release(self.kind);
    }
}

#[derive(Debug, Default)]
struct StreamSlot {
    ref_count: usize,
    generation: u64,
    cancel: Option<CancellationToken>,
    task: Option<JoinHandle<()>>,
}

struct TelemetryHubInner<K> {
    kernel: Arc<K>,
    snapshots: Arc<SnapshotStore>,
    traffic_capacity: usize,
    log_capacity: usize,
    closed_connections_capacity: usize,
    root_token: CancellationToken,
    slots: Mutex<[StreamSlot; 4]>,
    /// Shared across stream reconnects and discarded with the last lease.
    connections: Mutex<ConnectionSession>,
    usage: crate::usage::UsageFeed,
}

struct ConnectionSession {
    previous: Option<ConnectionFrame>,
    stats: ConnectionAggregator,
}

struct ConnectionFrame {
    rows: Arc<Vec<ConnectionInfo>>,
    received_at: Instant,
    generation: u64,
}

impl ConnectionFrame {
    fn diff(
        &self,
        generation: u64,
        now: Instant,
        current: &mut [ConnectionInfo],
        deltas: &mut Vec<(u64, u64, bool)>,
        capacity: usize,
    ) -> Vec<&ConnectionInfo> {
        let same_kernel = self.generation == generation;
        let elapsed = now
            .saturating_duration_since(self.received_at)
            .as_secs_f64();
        let mut remaining: HashMap<_, _> = self.rows.iter().map(|c| (c.id.as_str(), c)).collect();
        for conn in current {
            if same_kernel
                && let std::collections::hash_map::Entry::Occupied(entry) =
                    remaining.entry(conn.id.as_str())
                && entry.get().start_unix_ms == conn.start_unix_ms
            {
                let prev = entry.remove();
                let up = conn.upload_bytes.saturating_sub(prev.upload_bytes);
                let down = conn.download_bytes.saturating_sub(prev.download_bytes);
                if (MIN_BPS_ELAPSED_SECS..=MAX_BPS_ELAPSED_SECS).contains(&elapsed) {
                    conn.upload_bps = (up as f64 / elapsed).round() as u64;
                    conn.download_bps = (down as f64 / elapsed).round() as u64;
                }
                deltas.push((up, down, false));
            } else {
                deltas.push((conn.upload_bytes, conn.download_bytes, true));
            }
        }
        if capacity == 0 || remaining.is_empty() {
            return Vec::new();
        }
        let mut closed: Vec<_> = remaining.into_values().collect();
        let compare = |a: &&ConnectionInfo, b: &&ConnectionInfo| {
            a.start_unix_ms
                .cmp(&b.start_unix_ms)
                .then_with(|| a.id.cmp(&b.id))
        };
        // Keep exactly the suffix that would survive a full sort and bounded insertion.
        if closed.len() > capacity {
            let offset = closed.len() - capacity;
            closed.select_nth_unstable_by(offset, compare);
            closed.drain(..offset);
        }
        closed.sort_unstable_by(compare);
        closed
    }
}

impl<K> TelemetryHubInner<K> {
    fn clear_connections(&self) {
        let mut session = self.connections.lock().unwrap_or_else(|p| p.into_inner());
        session.previous = None;
        session.stats.clear();
        let current = self.snapshots.snapshot();
        if !current.activity.connections.is_empty()
            || !current.activity.connection_stats.is_empty()
            || current.activity.connection_stats.started_at_unix_secs != 0
        {
            self.snapshots.publish_activity(|activity| {
                activity.connections = Arc::new(Vec::new());
                activity.connection_stats = Arc::new(ConnectionStatsSnapshot::default());
            });
        }
    }
}

impl<K> Drop for TelemetryHubInner<K> {
    fn drop(&mut self) {
        self.root_token.cancel();
    }
}

impl<K: ProxyKernel> LeaseReleaser for TelemetryHubInner<K> {
    fn release(&self, kind: TelemetryKind) {
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        let slot = &mut slots[kind_index(kind)];
        slot.ref_count = slot.ref_count.saturating_sub(1);
        if slot.ref_count == 0 {
            if let Some(cancel) = slot.cancel.take() {
                cancel.cancel();
            }
            if kind == TelemetryKind::Connections {
                // Do not let a new lease inherit the previous session's accounting.
                self.clear_connections();
            }
        }
    }
}

/// Reference-counted telemetry stream hub feeding bounded ring buffers in [`SnapshotStore`].
pub struct TelemetryHub<K: ProxyKernel> {
    inner: Arc<TelemetryHubInner<K>>,
}

impl<K: ProxyKernel> Clone for TelemetryHub<K> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<K: ProxyKernel> std::fmt::Debug for TelemetryHub<K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelemetryHub")
            .field("traffic_capacity", &self.inner.traffic_capacity)
            .field("log_capacity", &self.inner.log_capacity)
            .field(
                "closed_connections_capacity",
                &self.inner.closed_connections_capacity,
            )
            .finish()
    }
}

impl<K: ProxyKernel> TelemetryHub<K> {
    /// Creates a new [`TelemetryHub`] with default ring buffer capacities
    /// (`300` traffic, `1000` logs, `200` closed connections).
    pub fn new(kernel: Arc<K>, snapshots: Arc<SnapshotStore>) -> Self {
        Self::with_all_capacities(
            kernel,
            snapshots,
            DEFAULT_TRAFFIC_HISTORY_CAPACITY,
            DEFAULT_LOG_CAPACITY,
            DEFAULT_CLOSED_CONNECTIONS_CAPACITY,
        )
    }

    /// Creates a new [`TelemetryHub`] with explicit traffic and log ring buffer capacities
    /// and the default closed-connection history capacity (`200`).
    pub fn with_capacities(
        kernel: Arc<K>,
        snapshots: Arc<SnapshotStore>,
        traffic_capacity: usize,
        log_capacity: usize,
    ) -> Self {
        Self::with_all_capacities(
            kernel,
            snapshots,
            traffic_capacity,
            log_capacity,
            DEFAULT_CLOSED_CONNECTIONS_CAPACITY,
        )
    }

    /// Creates a new [`TelemetryHub`] with explicit traffic, log, and closed-connection capacities.
    pub fn with_all_capacities(
        kernel: Arc<K>,
        snapshots: Arc<SnapshotStore>,
        traffic_capacity: usize,
        log_capacity: usize,
        closed_connections_capacity: usize,
    ) -> Self {
        Self {
            inner: Arc::new(TelemetryHubInner {
                kernel,
                snapshots,
                traffic_capacity,
                log_capacity,
                closed_connections_capacity,
                root_token: CancellationToken::new(),
                slots: Mutex::new(Default::default()),
                connections: Mutex::new(ConnectionSession {
                    previous: None,
                    stats: ConnectionAggregator::new(),
                }),
                usage: Default::default(),
            }),
        }
    }

    /// Acquires an RAII [`TelemetryLease`] for `kind`.
    ///
    /// When the reference count transitions `0 -> 1`, a background task is spawned to open
    /// `kernel.open_telemetry(kind)` and publish updates into [`SnapshotStore`].
    pub fn acquire(&self, kind: TelemetryKind) -> TelemetryLease {
        let mut slots = self.inner.slots.lock().unwrap_or_else(|p| p.into_inner());
        let slot = &mut slots[kind_index(kind)];
        slot.ref_count += 1;

        if slot.ref_count == 1 && !self.inner.root_token.is_cancelled() {
            slot.generation += 1;
            let generation = slot.generation;
            let cancel = self.inner.root_token.child_token();
            slot.cancel = Some(cancel.clone());

            let prev_task = slot.task.take();
            if let Some(prev) = prev_task {
                // Previous task's token is already cancelled; abort only if not finished.
                if !prev.is_finished() {
                    prev.abort();
                }
            }

            let inner = Arc::clone(&self.inner);
            slot.task = Some(tokio::spawn(async move {
                run_stream_loop(inner, kind, generation, cancel).await;
            }));
        }

        TelemetryLease {
            kind,
            releaser: Arc::clone(&self.inner) as Arc<dyn LeaseReleaser>,
        }
    }

    /// Start the sole usage recorder on this hub, sharing the existing connections stream.
    /// Returns `None` after shutdown or when another recorder is already subscribed.
    pub fn subscribe_usage(&self) -> Option<crate::UsageSubscription> {
        if self.inner.root_token.is_cancelled() {
            return None;
        }
        self.inner
            .usage
            .subscribe(|| self.acquire(TelemetryKind::Connections))
    }

    /// Returns the active lease reference count for `kind`.
    pub fn ref_count(&self, kind: TelemetryKind) -> usize {
        self.inner.slots.lock().unwrap_or_else(|p| p.into_inner())[kind_index(kind)].ref_count
    }

    /// Resets the session-scoped per-process and per-domain traffic statistics aggregator and
    /// publishes the cleared [`ConnectionStatsSnapshot`] into `ActivitySlice`.
    pub fn reset_connection_stats(&self) {
        let now_secs = (now_unix_ms() / 1_000) as i64;
        let mut session = self
            .inner
            .connections
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        session.stats.reset(now_secs);
        let fresh = Arc::new(session.stats.snapshot());
        self.inner.snapshots.publish_activity(|activity| {
            activity.connection_stats = fresh;
        });
    }

    /// Forces all currently leased telemetry streams (`ref_count > 0`) to cancel and reconnect
    /// immediately (for example after OS wake-from-sleep or a network interface transition).
    pub fn reconnect_all(&self) {
        if self.inner.root_token.is_cancelled() {
            return;
        }
        let kinds = [
            TelemetryKind::Traffic,
            TelemetryKind::Memory,
            TelemetryKind::Connections,
            TelemetryKind::Logs,
        ];
        for kind in kinds {
            self.reconnect(kind);
        }
    }

    /// Forces the leased telemetry stream for `kind` (if `ref_count > 0`) to cancel and reconnect
    /// immediately, for example after the kernel log level changes so `/logs` reopens with the
    /// new minimum severity. No-op when `kind` has no active lease.
    pub fn reconnect(&self, kind: TelemetryKind) {
        if self.inner.root_token.is_cancelled() {
            return;
        }
        let mut slots = self.inner.slots.lock().unwrap_or_else(|p| p.into_inner());
        let slot = &mut slots[kind_index(kind)];
        if slot.ref_count == 0 {
            return;
        }
        if let Some(prev_cancel) = slot.cancel.take() {
            prev_cancel.cancel();
            if kind == TelemetryKind::Connections {
                self.inner.usage.publish(
                    &self.inner.root_token,
                    self.inner.snapshots.snapshot().runtime.kernel_generation,
                    now_unix_ms(),
                    None,
                    &[],
                    &[],
                );
            }
        }
        if let Some(prev_task) = slot.task.take()
            && !prev_task.is_finished()
        {
            prev_task.abort();
        }
        slot.generation += 1;
        let generation = slot.generation;
        let cancel = self.inner.root_token.child_token();
        slot.cancel = Some(cancel.clone());
        let inner = Arc::clone(&self.inner);
        slot.task = Some(tokio::spawn(async move {
            run_stream_loop(inner, kind, generation, cancel).await;
        }));
    }

    /// Cancels all active telemetry stream tasks and awaits their termination.
    pub async fn shutdown(&self) {
        self.inner.root_token.cancel();

        let tasks: Vec<JoinHandle<()>> = {
            let mut slots = self.inner.slots.lock().unwrap_or_else(|p| p.into_inner());
            slots
                .iter_mut()
                .filter_map(|slot| {
                    slot.ref_count = 0;
                    if let Some(cancel) = slot.cancel.take() {
                        cancel.cancel();
                    }
                    slot.task.take()
                })
                .collect()
        };

        self.inner.clear_connections();

        for mut task in tasks {
            if tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
        }
    }
}

async fn run_stream_loop<K: ProxyKernel>(
    inner: Arc<TelemetryHubInner<K>>,
    kind: TelemetryKind,
    generation: u64,
    cancel: CancellationToken,
) {
    let mut backoff = INITIAL_RETRY_BACKOFF;
    let mut pending_logs: Vec<LogEntry> = Vec::new();

    loop {
        if cancel.is_cancelled() {
            break;
        }

        let kernel_generation = inner.snapshots.snapshot().runtime.kernel_generation;
        let open_result = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            res = inner.kernel.open_telemetry(kind) => res,
        };

        let mut stream = match open_result {
            Ok(stream) => {
                backoff = INITIAL_RETRY_BACKOFF;
                stream
            }
            Err(err) => {
                tracing::debug!(
                    ?kind,
                    generation,
                    error = %err,
                    "failed to open telemetry stream; retrying"
                );
                if !inner.snapshots.snapshot().runtime.kernel_running {
                    // Kernel is stopped: park quietly until Runtime reports kernel_running == true
                    // or the slow idle fallback expires, avoiding aggressive Named Pipe retries.
                    if wait_for_kernel_running_or_idle(
                        &inner.snapshots,
                        &cancel,
                        IDLE_RETRY_BACKOFF,
                    )
                    .await
                    {
                        break;
                    }
                    backoff = INITIAL_RETRY_BACKOFF;
                } else {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep(backoff) => {}
                    }
                    backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                }
                continue;
            }
        };

        let mut should_reconnect = false;
        let mut log_flush_deadline: Option<tokio::time::Instant> = None;

        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    flush_pending_logs(&inner, &cancel, &mut pending_logs);
                    break;
                }
                _ = wait_optional_deadline(log_flush_deadline), if log_flush_deadline.is_some() => {
                    flush_pending_logs(&inner, &cancel, &mut pending_logs);
                    log_flush_deadline = None;
                }
                item = stream.next() => {
                    match item {
                        Some(Ok(TelemetryEvent::Log(entry))) => {
                            pending_logs.push(entry);
                            if pending_logs.len() >= LOG_BATCH_MAX_SIZE {
                                flush_pending_logs(&inner, &cancel, &mut pending_logs);
                                log_flush_deadline = None;
                            } else if log_flush_deadline.is_none() {
                                log_flush_deadline = Some(
                                    tokio::time::Instant::now() + LOG_BATCH_FLUSH_INTERVAL,
                                );
                            }
                        }
                        Some(Ok(event)) => {
                            if matches!(event, TelemetryEvent::Connections { .. })
                                && inner.snapshots.snapshot().runtime.kernel_generation != kernel_generation
                            {
                                should_reconnect = true;
                                break;
                            }
                            apply_telemetry_event(&inner, &cancel, event, kernel_generation)
                        }
                        Some(Err(err)) => {
                            flush_pending_logs(&inner, &cancel, &mut pending_logs);
                            tracing::debug!(
                                ?kind,
                                generation,
                                error = %err,
                                "telemetry stream error; reconnecting"
                            );
                            should_reconnect = true;
                            break;
                        }
                        None => {
                            flush_pending_logs(&inner, &cancel, &mut pending_logs);
                            tracing::debug!(
                                ?kind,
                                generation,
                                "telemetry stream closed cleanly; reconnecting while leased"
                            );
                            should_reconnect = true;
                            break;
                        }
                    }
                }
            }
        }

        if should_reconnect && kind == TelemetryKind::Connections {
            inner
                .usage
                .publish(&cancel, kernel_generation, now_unix_ms(), None, &[], &[]);
        }
        if !should_reconnect || cancel.is_cancelled() {
            break;
        }

        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
    }

    flush_pending_logs(&inner, &cancel, &mut pending_logs);
}

async fn wait_optional_deadline(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending::<()>().await,
    }
}

/// Waits until `cancel` triggers (returns `true`), `RuntimeSlice::kernel_running` becomes `true`
/// (returns `false`), or `idle_timeout` elapses (returns `false`).
async fn wait_for_kernel_running_or_idle(
    snapshots: &SnapshotStore,
    cancel: &CancellationToken,
    idle_timeout: Duration,
) -> bool {
    let mut dirty_rx = snapshots.subscribe();
    if snapshots.snapshot().runtime.kernel_running {
        return false;
    }

    let sleep = tokio::time::sleep(idle_timeout);
    tokio::pin!(sleep);

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return true,
            _ = &mut sleep => return false,
            ev = dirty_rx.recv() => {
                match ev {
                    Ok(dirty) if dirty.domain == DomainKind::Runtime => {
                        if snapshots.snapshot().runtime.kernel_running {
                            return false;
                        }
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if snapshots.snapshot().runtime.kernel_running {
                            return false;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return false,
                }
            }
        }
    }
}

fn flush_pending_logs<K: ProxyKernel>(
    inner: &TelemetryHubInner<K>,
    cancel: &CancellationToken,
    pending_logs: &mut Vec<LogEntry>,
) {
    if cancel.is_cancelled() || pending_logs.is_empty() || inner.log_capacity == 0 {
        pending_logs.clear();
        return;
    }

    let batch = std::mem::take(pending_logs);
    inner.snapshots.publish_activity(|activity| {
        let ring = Arc::make_mut(&mut activity.logs);
        for entry in batch {
            push_bounded(ring, entry, inner.log_capacity);
        }
    });
}

fn apply_telemetry_event<K: ProxyKernel>(
    inner: &TelemetryHubInner<K>,
    cancel: &CancellationToken,
    event: TelemetryEvent,
    kernel_generation: u64,
) {
    if cancel.is_cancelled() {
        return;
    }
    match event {
        TelemetryEvent::Traffic(sample) => {
            inner.snapshots.publish_telemetry(|telemetry| {
                telemetry.upload_bps = sample.up_bps;
                telemetry.download_bps = sample.down_bps;
                push_bounded(
                    &mut telemetry.traffic_history,
                    sample,
                    inner.traffic_capacity,
                );
            });
        }
        TelemetryEvent::Memory(sample) => {
            // Mihomo's `/memory` stream intentionally emits `inuse: 0` on its first tick
            // ("make chart.js begin with zero"); ignore zero frames so reconnecting never
            // flashes `0 B` over a live reading.
            if sample.inuse_bytes > 0 {
                inner.snapshots.publish_telemetry(|telemetry| {
                    telemetry.memory_bytes = sample.inuse_bytes;
                });
            }
        }
        TelemetryEvent::Connections {
            upload_total,
            download_total,
            mut connections,
        } => {
            let mut session = inner.connections.lock().unwrap_or_else(|p| p.into_inner());
            if cancel.is_cancelled() {
                return;
            }
            let now = Instant::now();
            let now_ms = now_unix_ms();
            let counters = Some((upload_total, download_total));
            if connections.is_empty()
                && session
                    .previous
                    .as_ref()
                    .is_some_and(|p| p.generation == kernel_generation && p.rows.is_empty())
            {
                inner
                    .usage
                    .publish(cancel, kernel_generation, now_ms, counters, &[], &[]);
            } else {
                let mut deltas = Vec::with_capacity(connections.len());
                let previous = session.previous.take();
                let closed = if let Some(frame) = &previous {
                    frame.diff(
                        kernel_generation,
                        now,
                        &mut connections,
                        &mut deltas,
                        inner.closed_connections_capacity,
                    )
                } else {
                    deltas.extend(
                        connections
                            .iter()
                            .map(|conn| (conn.upload_bytes, conn.download_bytes, true)),
                    );
                    Vec::new()
                };
                inner.usage.publish(
                    cancel,
                    kernel_generation,
                    now_ms,
                    counters,
                    &connections,
                    &deltas,
                );
                session.stats.ingest_frame(&connections, &deltas, now_ms);
                let stats_snapshot = Arc::new(session.stats.snapshot());
                let rows = Arc::new(connections);
                session.previous = Some(ConnectionFrame {
                    rows: Arc::clone(&rows),
                    received_at: now,
                    generation: kernel_generation,
                });
                inner.snapshots.publish_activity(|activity| {
                    activity.connection_generation = kernel_generation;
                    activity.connections = rows;
                    activity.connection_stats = stats_snapshot;
                    if !closed.is_empty() {
                        if closed.len() == inner.closed_connections_capacity {
                            activity.closed_connections =
                                Arc::new(VecDeque::with_capacity(closed.len()));
                        }
                        let ring = Arc::make_mut(&mut activity.closed_connections);
                        for conn in closed {
                            let mut info = conn.clone();
                            info.upload_bps = 0;
                            info.download_bps = 0;
                            push_bounded(
                                ring,
                                ClosedConnectionInfo {
                                    info,
                                    closed_unix_ms: now_ms,
                                },
                                inner.closed_connections_capacity,
                            );
                        }
                    }
                });
            }

            let current = inner.snapshots.snapshot();
            if current.telemetry.total_upload_bytes != upload_total
                || current.telemetry.total_download_bytes != download_total
            {
                inner.snapshots.publish_telemetry(|telemetry| {
                    telemetry.total_upload_bytes = upload_total;
                    telemetry.total_download_bytes = download_total;
                });
            }
        }
        TelemetryEvent::Log(entry) => {
            inner.snapshots.publish_activity(|activity| {
                let ring = Arc::make_mut(&mut activity.logs);
                push_bounded(ring, entry, inner.log_capacity);
            });
        }
    }
}

fn push_bounded<T>(ring: &mut VecDeque<T>, item: T, capacity: usize) {
    if capacity == 0 {
        return;
    }
    while ring.len() >= capacity {
        ring.pop_front();
    }
    ring.push_back(item);
}

fn now_unix_ms() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    u64::try_from(millis).unwrap_or(u64::MAX)
}

const fn kind_index(kind: TelemetryKind) -> usize {
    match kind {
        TelemetryKind::Traffic => 0,
        TelemetryKind::Memory => 1,
        TelemetryKind::Connections => 2,
        TelemetryKind::Logs => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tokio::sync::mpsc;
    use verve_kernel::{
        ConfigDiagnostic, ControlEndpoint, KernelCapabilities, KernelError, ProviderKind,
        ProxyTopology, RuleSnapshot, TelemetryStream,
    };

    struct ScriptedTelemetryKernel {
        streams: Mutex<VecDeque<mpsc::Receiver<Result<TelemetryEvent, KernelError>>>>,
    }

    impl ScriptedTelemetryKernel {
        fn new(streams: Vec<mpsc::Receiver<Result<TelemetryEvent, KernelError>>>) -> Self {
            Self {
                streams: Mutex::new(streams.into()),
            }
        }
    }

    impl ProxyKernel for ScriptedTelemetryKernel {
        fn capabilities(&self) -> KernelCapabilities {
            KernelCapabilities::default()
        }
        fn set_secret(&self, _secret: Option<String>) {}
        fn set_endpoint(&self, _endpoint: ControlEndpoint) {}
        async fn fetch_version(&self) -> Result<Option<String>, KernelError> {
            Ok(Some("1.19".into()))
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
            Ok(10)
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
            let rx = self
                .streams
                .lock()
                .expect("streams lock")
                .pop_front()
                .ok_or(KernelError::Unsupported("no more streams"))?;
            let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|item| (item, rx))
            });
            Ok(Box::pin(stream))
        }
    }

    #[tokio::test]
    async fn device_history_records_only_observed_increments_and_releases_on_pause() {
        use crate::UsageScope;
        use verve_config::{ConfigManager, UsageDimension, UsagePeriod};
        use verve_kernel::{DirectProcessSupervisor, KernelSupervisor};
        let dir = tempfile::tempdir().unwrap();
        let start = |rx| {
            crate::AppCoordinator::spawn(
                ConfigManager::open(dir.path()).unwrap(),
                verve_compiler::CompilerPipeline::default(),
                KernelSupervisor::Direct(DirectProcessSupervisor::new()),
                Arc::new(ScriptedTelemetryKernel::new(vec![rx])),
                crate::CoordinatorConfig::default(),
            )
            .unwrap()
        };
        let (tx, rx) = mpsc::channel(12);
        let mut handle = start(rx);
        let snapshots = handle.snapshots().clone();
        let bus = handle.bus();
        let history = || bus.usage_history(UsagePeriod::Hour, 0..i64::MAX);
        assert!(!history().await.unwrap().recording);
        let processes = UsageScope {
            processes: true,
            domains: false,
        };
        let domains = UsageScope {
            processes: false,
            domains: true,
        };
        assert!(bus.set_usage_scope(processes).await.is_err());
        assert_eq!(handle.telemetry().ref_count(TelemetryKind::Connections), 0);
        assert!(!dir.path().join("usage.db").exists());
        bus.set_usage_recording(true).await.unwrap();
        bus.set_usage_recording(true).await.unwrap();
        assert_eq!(handle.telemetry().ref_count(TelemetryKind::Connections), 1);
        let emit = |n| {
            let snapshots = snapshots.clone();
            let tx = tx.clone();
            async move {
                tx.send(Ok(TelemetryEvent::Connections {
                    upload_total: n,
                    download_total: 2 * n,
                    connections: vec![ConnectionInfo {
                        process: "test.exe".into(),
                        process_path: r"C:\Private\test.exe".into(),
                        ..make_conn("stable", n, 2 * n)
                    }],
                }))
                .await
                .unwrap();
                tokio::time::timeout(Duration::from_secs(3), async {
                    while snapshots.snapshot().telemetry.total_upload_bytes != n {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
            }
        };
        emit(100).await;
        emit(109).await;
        for _ in 0..2 {
            let h = history().await.unwrap();
            assert!(h.recording);
            assert_eq!(h.buckets.iter().map(|b| b.upload_bytes).sum::<u64>(), 9);
        }
        let details = |dimension| bus.usage_details(UsagePeriod::Hour, 0..i64::MAX, dimension);
        assert!(details(UsageDimension::Process).await.unwrap().is_empty());
        bus.set_usage_scope(processes).await.unwrap();
        emit(110).await;
        emit(120).await;
        let apps = details(UsageDimension::Process).await.unwrap();
        assert!(
            apps.iter()
                .any(|r| r.label.as_deref() == Some("test.exe") && r.upload_bytes == 10)
        );
        assert!(details(UsageDimension::Domain).await.unwrap().is_empty());
        bus.set_usage_scope(domains).await.unwrap();
        emit(130).await;
        emit(150).await;
        let names = details(UsageDimension::Domain).await.unwrap();
        assert!(
            names
                .iter()
                .any(|r| r.label.as_deref() == Some("example.com") && r.download_bytes == 40)
        );
        assert_eq!(details(UsageDimension::Process).await.unwrap(), apps);
        assert_eq!(
            history()
                .await
                .unwrap()
                .buckets
                .iter()
                .map(|b| b.upload_bytes)
                .sum::<u64>(),
            50
        );
        bus.clear_usage_history().await.unwrap();
        assert!(history().await.unwrap().buckets.is_empty());
        assert!(details(UsageDimension::Domain).await.unwrap().is_empty());
        assert!(details(UsageDimension::Process).await.unwrap().is_empty());
        emit(160).await;
        emit(163).await;
        handle.shutdown().await.unwrap();
        let (_tx, rx) = mpsc::channel(8);
        let mut restored = start(rx);
        let bus = restored.bus();
        let h = bus
            .usage_history(UsagePeriod::Day, 0..i64::MAX)
            .await
            .unwrap();
        assert!(h.recording);
        assert_eq!(h.buckets.iter().map(|b| b.download_bytes).sum::<u64>(), 6);
        assert_eq!(h.scope, domains);
        bus.set_usage_recording(false).await.unwrap();
        assert!(
            !bus.usage_details(UsagePeriod::Day, 0..i64::MAX, UsageDimension::Domain)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            restored.telemetry().ref_count(TelemetryKind::Connections),
            0
        );
        bus.clear_usage_history().await.unwrap();
        assert!(
            bus.usage_history(UsagePeriod::Day, 0..i64::MAX)
                .await
                .unwrap()
                .buckets
                .is_empty()
        );
        bus.set_usage_recording(true).await.unwrap();
        assert_eq!(
            bus.usage_history(UsagePeriod::Day, 0..i64::MAX)
                .await
                .unwrap()
                .scope,
            UsageScope::default()
        );
        restored.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn usage_shares_the_active_stream_and_detaches_synchronously() {
        let snapshots = Arc::new(SnapshotStore::default());
        let (tx, rx) = mpsc::channel(8);
        let kernel = Arc::new(ScriptedTelemetryKernel::new(vec![rx]));
        let hub = TelemetryHub::new(kernel, Arc::clone(&snapshots));
        assert_eq!(hub.ref_count(TelemetryKind::Connections), 0);
        let view = hub.acquire(TelemetryKind::Connections);
        let emit = |n| {
            let snapshots = snapshots.clone();
            let tx = tx.clone();
            async move {
                tx.send(Ok(TelemetryEvent::Connections {
                    upload_total: n,
                    download_total: 2 * n,
                    connections: Vec::new(),
                }))
                .await
                .unwrap();
                tokio::time::timeout(Duration::from_secs(3), async {
                    while snapshots.snapshot().telemetry.total_upload_bytes != n {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
            }
        };
        emit(20).await;
        let mut usage = hub.subscribe_usage().unwrap();
        assert!(hub.subscribe_usage().is_none());
        assert_eq!(hub.ref_count(TelemetryKind::Connections), 2);
        emit(25).await;
        emit(30).await;
        let first = usage.flush();
        assert_eq!(first.len(), 1);
        assert_eq!((first[0].upload_bytes, first[0].download_bytes), (5, 10));
        assert!(usage.flush().is_empty());
        emit(33).await;
        drop(view);
        let tail = std::thread::spawn(move || usage.finish()).join().unwrap();
        assert_eq!(tail[0].upload_bytes, 3);
        assert_eq!(hub.ref_count(TelemetryKind::Connections), 0);
        drop(hub.subscribe_usage().unwrap());
        assert_eq!(hub.ref_count(TelemetryKind::Connections), 0);
        hub.shutdown().await;
        assert!(hub.subscribe_usage().is_none());
    }

    #[tokio::test]
    async fn usage_permissions_change_without_losing_totals_or_replaying_older_labels() {
        let hub = TelemetryHub::new(
            Arc::new(ScriptedTelemetryKernel::new(Vec::new())),
            Arc::new(SnapshotStore::default()),
        );
        let mut usage = hub.subscribe_usage().unwrap();
        let emit = |generation, n| {
            let mut conn = make_conn("active", n, 2 * n);
            conn.process = "测试.EXE".into();
            conn.process_path = r"C:\user\测试.EXE".into();
            conn.host = "WWW.Example.COM.".into();
            apply_telemetry_event(
                &hub.inner,
                &hub.inner.root_token,
                TelemetryEvent::Connections {
                    upload_total: n,
                    download_total: 2 * n,
                    connections: vec![conn],
                },
                generation,
            );
        };
        emit(1, 1000);
        emit(1, 1005);
        let plain = usage.flush_detailed().pop().unwrap();
        assert_eq!(plain.totals.download_bytes, 10);
        assert!(plain.processes.is_empty() && plain.domains.is_empty());

        usage.set_details(true, false);
        emit(1, 1010);
        emit(1, 1012);
        let process = usage.flush_detailed().pop().unwrap();
        assert_eq!(process.totals.upload_bytes, 7);
        assert_eq!(process.processes[0].label.as_deref(), Some("测试.exe"));
        assert_eq!(process.processes[0].upload_bytes, 2);
        assert!(process.domains.is_empty());
        emit(1, 1014);
        assert!(usage.take_ready_detailed().is_empty());
        emit(1, 1015);
        usage.set_details(false, true);
        emit(1, 1016);
        emit(1, 1019);
        let domain = usage.flush_detailed().pop().unwrap();
        assert_eq!(domain.totals.upload_bytes, 7);
        assert!(domain.processes.is_empty());
        assert_eq!(domain.domains[0].label.as_deref(), Some("www.example.com"));
        assert_eq!(domain.domains[0].download_bytes, 6);

        usage.set_details(true, true);
        emit(1, 1020);
        emit(1, 1025);
        usage.reset();
        emit(1, 1027);
        emit(2, 4000);
        emit(2, 4005);
        let both = usage.finish_detailed();
        assert_eq!(both.len(), 1);
        assert_eq!(both[0].totals.kernel_generation, 2);
        assert_eq!(both[0].totals.gaps, 1);
        assert_eq!(both[0].totals.upload_bytes, 5);
        assert_eq!(both[0].processes[0].upload_bytes, 5);
        assert_eq!(both[0].domains[0].upload_bytes, 5);
        assert_eq!(hub.ref_count(TelemetryKind::Connections), 0);
    }

    #[tokio::test]
    async fn usage_filters_untrusted_labels_and_counts_new_connections_only_since_last_frame() {
        let hub = TelemetryHub::new(
            Arc::new(ScriptedTelemetryKernel::new(Vec::new())),
            Arc::new(SnapshotStore::default()),
        );
        let mut usage = hub.subscribe_usage().unwrap();
        usage.set_details(true, true);
        let emit = |ms, counters, connections: &[ConnectionInfo], deltas: &[(u64, u64, bool)]| {
            hub.inner
                .usage
                .publish(&hub.inner.root_token, 1, ms, counters, connections, deltas);
        };
        emit(1000, Some((5, 10)), &[], &[]);
        let rows = (0..70)
            .map(|i| {
                let mut conn = make_conn("private", 1, 1);
                conn.process = format!("app{i}.exe");
                conn.host = format!("site{i}.org");
                conn.start_unix_ms = 1500;
                conn
            })
            .collect::<Vec<_>>();
        emit(2000, Some((75, 80)), &rows, &[(1, 1, true); 70]);
        let unsafe_names = [
            "192.0.2.1",
            "::1",
            "https://example.org",
            r"C:\test.exe",
            "/usr/bin/app",
        ];
        let invalid: Vec<_> = unsafe_names
            .iter()
            .map(|name| {
                let mut conn = make_conn("private", 1, 1);
                conn.process = name.to_string();
                conn.host = name.to_string();
                conn
            })
            .collect();
        emit(3000, Some((80, 85)), &invalid, &[(1, 1, false); 5]);
        let first = usage.flush_detailed().pop().unwrap();
        for view in [&first.domains, &first.processes] {
            assert_eq!(view.len(), 65);
            assert_eq!(
                view.iter()
                    .find(|r| r.label.is_none())
                    .unwrap()
                    .upload_bytes,
                11
            );
            assert_eq!(view.iter().map(|r| r.download_bytes).sum::<u64>(), 75);
        }
        emit(4000, Some((90, 90)), &rows[..1], &[(1, 1, true)]);
        let stale = usage.flush_detailed().pop().unwrap();
        assert!(stale.processes.is_empty() && stale.domains.is_empty());
        emit(5000, Some((91, 95)), &invalid, &[(1, 1, false); 5]);
        let mismatch = usage.flush_detailed().pop().unwrap();
        for view in [&mismatch.domains, &mismatch.processes] {
            assert_eq!(view.len(), 1);
            assert_eq!(view[0].label, None);
            assert_eq!(view[0].upload_bytes, 0);
            assert_eq!(view[0].download_bytes, 5);
        }
        emit(6000, None, &[], &[]);
        emit(7000, Some((901, 905)), &rows[..1], &[(800, 800, false)]);
        emit(8000, Some((902, 906)), &rows[..1], &[(1, 1, false)]);
        let tail = usage.finish_detailed();
        assert_eq!(tail[0].totals.gaps, 1);
        assert!(tail[0].processes.is_empty());
        assert_eq!(tail[1].domains[0].download_bytes, 1);
    }

    #[tokio::test]
    async fn attribution_stays_with_hourly_totals_and_drops_the_first_delta_after_lag() {
        let hub = TelemetryHub::new(
            Arc::new(ScriptedTelemetryKernel::new(Vec::new())),
            Arc::new(SnapshotStore::default()),
        );
        let mut usage = hub.subscribe_usage().unwrap();
        usage.set_details(true, true);
        let mut conn = make_conn("active", 0, 0);
        for n in 0..300 {
            conn.process = format!("app{n}.exe");
            let ms = 3_599_800 + n;
            hub.inner.usage.publish(
                &hub.inner.root_token,
                1,
                ms,
                Some((n, n)),
                std::slice::from_ref(&conn),
                &[(1, 1, false)],
            );
        }
        let result = usage.finish_detailed();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].totals.gaps, 44);
        assert_eq!(result[0].totals.upload_bytes, 155);
        assert_eq!(result[1].totals.upload_bytes, 100);
        for batch in result {
            assert_eq!(batch.processes.len(), 65);
            assert_eq!(
                batch.processes.iter().map(|p| p.upload_bytes).sum::<u64>(),
                batch.totals.upload_bytes
            );
            assert_eq!(batch.domains[0].download_bytes, batch.totals.download_bytes);
        }
    }

    #[tokio::test]
    async fn usage_reset_replaces_queue_and_discards_pending_bytes_and_gaps() {
        let hub = TelemetryHub::new(
            Arc::new(ScriptedTelemetryKernel::new(Vec::new())),
            Arc::new(SnapshotStore::default()),
        );
        let mut usage = hub.subscribe_usage().unwrap();
        let emit = |n| {
            hub.inner
                .usage
                .publish(&hub.inner.root_token, 1, 1000, Some((n, n)), &[], &[])
        };
        emit(120);
        emit(125);
        emit(0);
        assert!(usage.take_ready().is_empty());
        emit(202);
        emit(205);
        usage.reset();
        emit(300);
        assert!(usage.flush().is_empty());
        emit(302);
        let batch = usage.finish();
        assert_eq!(batch.len(), 1);
        assert_eq!((batch[0].upload_bytes, batch[0].gaps), (2, 0));
    }

    #[tokio::test]
    async fn usage_overflow_reports_dropped_frames_and_drains_the_whole_tail() {
        let hub = TelemetryHub::new(
            Arc::new(ScriptedTelemetryKernel::new(Vec::new())),
            Arc::new(SnapshotStore::default()),
        );
        let usage = hub.subscribe_usage().unwrap();
        for n in 0..300 {
            hub.inner
                .usage
                .publish(&hub.inner.root_token, 1, 1000, Some((n, n)), &[], &[]);
        }
        let result = usage.finish();
        assert_eq!(result.len(), 1);
        assert_eq!((result[0].upload_bytes, result[0].gaps), (255, 44));
    }

    fn make_conn(id: &str, upload: u64, download: u64) -> ConnectionInfo {
        ConnectionInfo {
            id: id.into(),
            network: "tcp".into(),
            conn_type: "HTTP".into(),
            source_ip: "127.0.0.1".into(),
            source_port: "12345".into(),
            destination_ip: Some("1.1.1.1".into()),
            destination_port: Some(443),
            host: "example.com".into(),
            process: String::new(),
            process_path: String::new(),
            sniff_host: String::new(),
            rule: "MATCH".into(),
            rule_payload: String::new(),
            chains: vec!["Proxy".into()],
            upload_bytes: upload,
            download_bytes: download,
            upload_bps: 0,
            download_bps: 0,
            start_unix_ms: 0,
        }
    }

    #[tokio::test]
    async fn shared_frame_keeps_only_the_ordered_closed_tail_and_releases_live_rows() {
        let snapshots = Arc::new(SnapshotStore::default());
        let hub = TelemetryHub::with_all_capacities(
            Arc::new(ScriptedTelemetryKernel::new(Vec::new())),
            snapshots.clone(),
            0,
            0,
            2,
        );
        let lease = hub.acquire(TelemetryKind::Connections);
        let emit = |connections| {
            apply_telemetry_event(
                &hub.inner,
                &hub.inner.root_token,
                TelemetryEvent::Connections {
                    connections,
                    upload_total: 0,
                    download_total: 0,
                },
                1,
            )
        };
        let row = |id, start| {
            let mut c = make_conn(id, 10, 20);
            c.start_unix_ms = start;
            c.upload_bps = 25;
            c
        };
        emit(vec![
            row("x", 1),
            row("d", 2),
            row("b", 2),
            row("c", 2),
            row("a", 3),
        ]);
        let first = snapshots.snapshot().activity.connections.clone();
        assert!(Arc::ptr_eq(
            &first,
            &hub.inner
                .connections
                .lock()
                .unwrap()
                .previous
                .as_ref()
                .unwrap()
                .rows
        ));
        emit(vec![row("a", 3), row("c", 4)]);
        let last = Arc::downgrade(&snapshots.snapshot().activity.connections);
        let closed = snapshots.snapshot().activity.closed_connections.clone();
        assert_eq!(
            closed
                .iter()
                .map(|c| c.info.id.as_str())
                .collect::<Vec<_>>(),
            ["c", "d"]
        );
        assert_eq!(closed[0].info.start_unix_ms, 2);
        assert!(closed.iter().all(|c| c.info.upload_bps == 0));
        assert!(first.iter().all(|c| c.upload_bps == 25));
        assert_eq!(
            snapshots
                .snapshot()
                .activity
                .connection_stats
                .total_upload_bytes,
            60
        );
        drop(lease);
        assert!(last.upgrade().is_none());
        assert!(snapshots.snapshot().activity.connection_stats.is_empty());
        assert_eq!(snapshots.snapshot().activity.closed_connections, closed);
    }

    #[tokio::test]
    async fn idle_frames_preserve_usage_and_generation_without_republishing_empty_rows() {
        let snapshots = Arc::new(SnapshotStore::default());
        let hub = TelemetryHub::new(
            Arc::new(ScriptedTelemetryKernel::new(Vec::new())),
            snapshots.clone(),
        );
        let mut recorder = hub.subscribe_usage().unwrap();
        recorder.set_details(true, true);
        let emit = |generation, n| {
            apply_telemetry_event(
                &hub.inner,
                &hub.inner.root_token,
                TelemetryEvent::Connections {
                    connections: vec![],
                    upload_total: n,
                    download_total: n,
                },
                generation,
            )
        };
        emit(1, 100);
        let first = snapshots.snapshot();
        emit(1, 105);
        let second = snapshots.snapshot();
        assert!(Arc::ptr_eq(&first.activity, &second.activity));
        assert_eq!(second.telemetry.total_upload_bytes, 105);
        let sample = recorder.flush_detailed().pop().unwrap();
        assert_eq!(sample.totals.upload_bytes, 5);
        assert!(sample.processes.is_empty() && sample.domains.is_empty());
        emit(2, 1);
        assert_eq!(snapshots.snapshot().activity.connection_generation, 2);
        drop(recorder);
        assert!(hub.inner.connections.lock().unwrap().previous.is_none());
    }

    // Measures delivery after decoding. Frame construction is outside the timed region.
    #[test]
    #[ignore = "manual telemetry measurements"]
    fn measure_connection_frames() {
        let runs = std::env::var("VERVE_SAMPLE_COUNT")
            .map_or(1, |v| v.parse::<usize>().expect("sample count"));
        for domains in [100, 10_000] {
            let hub = TelemetryHub::new(
                Arc::new(ScriptedTelemetryKernel::new(Vec::new())),
                Arc::new(SnapshotStore::default()),
            );
            let emit = |connections: Vec<ConnectionInfo>| {
                let started = Instant::now();
                apply_telemetry_event(
                    &hub.inner,
                    &hub.inner.root_token,
                    TelemetryEvent::Connections {
                        upload_total: 0,
                        download_total: 0,
                        connections,
                    },
                    1,
                );
                started.elapsed().as_micros()
            };
            for round in 0..=runs {
                let conns = (0..10_000)
                    .map(|id| {
                        let mut conn = make_conn(&id.to_string(), round as u64, 2 * round as u64);
                        conn.host = format!("site-{}.test", id % domains);
                        conn.process = format!("proc-{}.exe", id % 50);
                        conn
                    })
                    .collect();
                let micros = emit(conns);
                let snapshot = hub.inner.snapshots.snapshot();
                assert_eq!(snapshot.activity.connections.len(), 10_000);
                assert_eq!(
                    snapshot.activity.connection_stats.total_upload_bytes,
                    10_000 * round as u64
                );
                if round > 0 {
                    println!("frame domains={domains} run={round} us={micros}");
                }
            }
            let closed = emit(Vec::new());
            let initial = hub.inner.snapshots.snapshot().activity.connections_rev;
            let start = Instant::now();
            for _ in 0..100 {
                emit(Vec::new());
            }
            let elapsed = start.elapsed().as_micros();
            let published = hub.inner.snapshots.snapshot().activity.connections_rev - initial;
            println!(
                "tail domains={domains} close_us={closed} idle100_us={elapsed} revisions={published}"
            );
        }
    }

    #[tokio::test]
    async fn stale_connections_frame_reopens_stream_without_reusing_old_ids() {
        let snapshots = Arc::new(SnapshotStore::default());
        snapshots.publish_runtime(|r| r.kernel_running = true);
        let (tx1, rx1) = mpsc::channel(8);
        let (tx2, rx2) = mpsc::channel(8);
        let kernel = Arc::new(ScriptedTelemetryKernel::new(vec![rx1, rx2]));
        let hub = TelemetryHub::new(kernel, Arc::clone(&snapshots));
        let _lease = hub.acquire(TelemetryKind::Connections);
        let frame = |bytes| {
            Ok(TelemetryEvent::Connections {
                connections: vec![make_conn("c1", bytes, 0)],
                upload_total: bytes,
                download_total: 0,
            })
        };
        let wait_for = |bytes| {
            let snapshots = snapshots.clone();
            tokio::time::timeout(Duration::from_secs(3), async move {
                while !snapshots
                    .snapshot()
                    .activity
                    .connections
                    .first()
                    .is_some_and(|c| c.upload_bytes == bytes)
                {
                    tokio::task::yield_now().await;
                }
            })
        };
        tx1.send(frame(20)).await.unwrap();
        wait_for(20).await.unwrap();
        snapshots.publish_runtime(|r| r.kernel_pid = Some(123));
        tx1.send(frame(500)).await.unwrap();
        tx2.send(frame(30)).await.unwrap();
        wait_for(30).await.unwrap();
        let snapshot = snapshots.snapshot();
        assert_eq!(
            snapshot.activity.connection_generation,
            snapshot.runtime.kernel_generation
        );
        assert_eq!(snapshot.activity.connection_stats.total_upload_bytes, 50);
        assert_eq!(snapshot.activity.closed_connections.len(), 1);
    }

    #[tokio::test]
    async fn reconnect_preserves_prev_conns_and_avoids_duplicate_closed_or_bogus_bps() {
        let snapshots = Arc::new(SnapshotStore::default());
        snapshots.publish_runtime(|r| r.kernel_running = true);

        let (tx1, rx1) = mpsc::channel(8);
        let (tx2, rx2) = mpsc::channel(8);
        let kernel = Arc::new(ScriptedTelemetryKernel::new(vec![rx1, rx2]));
        let hub = TelemetryHub::new(kernel, Arc::clone(&snapshots));
        let _lease = hub.acquire(TelemetryKind::Connections);

        // First stream delivers conn-1 and conn-2.
        tx1.send(Ok(TelemetryEvent::Connections {
            connections: vec![make_conn("c1", 1000, 2000), make_conn("c2", 500, 500)],
            upload_total: 1500,
            download_total: 2500,
        }))
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(snapshots.snapshot().activity.connections.len(), 2);

        // Reconnect while leased: prev_conns must stay preserved across reconnect_all().
        hub.reconnect_all();
        tokio::time::sleep(Duration::from_millis(80)).await;

        // Second stream arrives with only c1 (updated bytes); c2 disappeared and must be recorded
        // in closed_connections because prev_conns survived reconnect!
        tx2.send(Ok(TelemetryEvent::Connections {
            connections: vec![make_conn("c1", 2000, 4000)],
            upload_total: 2500,
            download_total: 4500,
        }))
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;

        let snap = snapshots.snapshot();
        assert_eq!(snap.activity.connections.len(), 1);
        assert_eq!(snap.activity.closed_connections.len(), 1);
        assert_eq!(snap.activity.closed_connections[0].info.id, "c2");
        assert!(snap.activity.connections[0].upload_bps > 0);
        // ConnectionAggregator accumulated both c1 (2000/4000) and closed c2 (500/500).
        assert_eq!(snap.activity.connection_stats.total_upload_bytes, 2500);
        assert_eq!(snap.activity.connection_stats.total_download_bytes, 4500);
        assert!(snap.activity.connection_stats_rev > 0);

        // Reset clears counters & buckets while keeping lease active.
        hub.reset_connection_stats();
        assert!(snapshots.snapshot().activity.connection_stats.is_empty());

        // Send a fresh frame after reset, then drop the last Connections lease -> must clear
        // non-empty connection_stats and internal aggregator immediately.
        tx2.send(Ok(TelemetryEvent::Connections {
            connections: vec![make_conn("c3", 300, 700)],
            upload_total: 2800,
            download_total: 5200,
        }))
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            snapshots
                .snapshot()
                .activity
                .connection_stats
                .total_download_bytes,
            700
        );

        drop(_lease);
        assert_eq!(hub.ref_count(TelemetryKind::Connections), 0);
        assert!(snapshots.snapshot().activity.connections.is_empty());
        assert!(snapshots.snapshot().activity.connection_stats.is_empty());

        hub.shutdown().await;
    }
}
