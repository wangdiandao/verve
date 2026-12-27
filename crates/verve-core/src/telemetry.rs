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
    /// Preserved across [`TelemetryHub::reconnect`] so reconnecting the `/connections` WebSocket
    /// does not lose byte baselines or falsely mark live connections as newly opened.
    prev_conns: Mutex<HashMap<String, (ConnectionInfo, Instant)>>,
    /// Session-scoped per-process and per-domain traffic aggregator updated on every
    /// `TelemetryKind::Connections` frame and cleared immediately when the last lease drops.
    conn_agg: Mutex<ConnectionAggregator>,
    usage: crate::usage::UsageFeed,
}

impl<K> Drop for TelemetryHubInner<K> {
    fn drop(&mut self) {
        self.root_token.cancel();
    }
}

impl<K: ProxyKernel> LeaseReleaser for TelemetryHubInner<K> {
    fn release(&self, kind: TelemetryKind) {
        let should_clear_connections = {
            let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
            let slot = &mut slots[kind_index(kind)];
            slot.ref_count = slot.ref_count.saturating_sub(1);
            if slot.ref_count == 0 {
                if let Some(cancel) = slot.cancel.take() {
                    cancel.cancel();
                }
                kind == TelemetryKind::Connections
            } else {
                false
            }
        };

        if should_clear_connections {
            self.prev_conns
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clear();
            self.conn_agg
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clear();
            let current = self.snapshots.snapshot();
            if !current.activity.connections.is_empty()
                || !current.activity.connection_stats.is_empty()
            {
                self.snapshots.publish_activity(|activity| {
                    activity.connections = Arc::new(Vec::new());
                    activity.connection_stats = Arc::new(ConnectionStatsSnapshot::default());
                });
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
                prev_conns: Mutex::new(HashMap::new()),
                conn_agg: Mutex::new(ConnectionAggregator::new()),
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
        let fresh = {
            let mut agg = self
                .inner
                .conn_agg
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            agg.reset(now_secs);
            Arc::new(agg.snapshot())
        };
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

        self.inner
            .prev_conns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();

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
                .publish(&cancel, kernel_generation, now_unix_ms(), None);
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
            let now = Instant::now();
            let now_ms = now_unix_ms();
            inner.usage.publish(
                cancel,
                kernel_generation,
                now_ms,
                Some((upload_total, download_total)),
            );
            let mut newly_closed: Vec<ClosedConnectionInfo> = Vec::new();
            let mut deltas: Vec<(u64, u64, bool)> = Vec::with_capacity(connections.len());
            {
                let mut prev_conns = inner.prev_conns.lock().unwrap_or_else(|p| p.into_inner());
                let mut next_conns = HashMap::with_capacity(connections.len());
                let same_kernel =
                    inner.snapshots.snapshot().activity.connection_generation == kernel_generation;
                for conn in &mut connections {
                    if same_kernel
                        && prev_conns
                            .get(&conn.id)
                            .is_some_and(|(prev, _)| prev.start_unix_ms == conn.start_unix_ms)
                        && let Some((prev_info, prev_at)) = prev_conns.remove(&conn.id)
                    {
                        let dup = conn.upload_bytes.saturating_sub(prev_info.upload_bytes);
                        let ddown = conn.download_bytes.saturating_sub(prev_info.download_bytes);
                        let elapsed = now.saturating_duration_since(prev_at).as_secs_f64();
                        if (MIN_BPS_ELAPSED_SECS..=MAX_BPS_ELAPSED_SECS).contains(&elapsed) {
                            conn.upload_bps = (dup as f64 / elapsed).round() as u64;
                            conn.download_bps = (ddown as f64 / elapsed).round() as u64;
                        }
                        deltas.push((dup, ddown, false));
                    } else {
                        deltas.push((conn.upload_bytes, conn.download_bytes, true));
                    }
                    next_conns.insert(conn.id.clone(), (conn.clone(), now));
                }

                if !prev_conns.is_empty() && inner.closed_connections_capacity > 0 {
                    newly_closed.reserve(prev_conns.len());
                    for (_, (mut closed_info, _)) in prev_conns.drain() {
                        closed_info.upload_bps = 0;
                        closed_info.download_bps = 0;
                        newly_closed.push(ClosedConnectionInfo {
                            info: closed_info,
                            closed_unix_ms: now_ms,
                        });
                    }
                    newly_closed.sort_by(|a, b| {
                        a.info
                            .start_unix_ms
                            .cmp(&b.info.start_unix_ms)
                            .then_with(|| a.info.id.cmp(&b.info.id))
                    });
                } else {
                    prev_conns.clear();
                }

                *prev_conns = next_conns;
            }

            let stats_snapshot = {
                let mut agg = inner.conn_agg.lock().unwrap_or_else(|p| p.into_inner());
                agg.ingest_frame(&connections, &deltas, now_ms);
                Arc::new(agg.snapshot())
            };

            inner.snapshots.publish_activity(|activity| {
                activity.connection_generation = kernel_generation;
                activity.connections = Arc::new(connections);
                activity.connection_stats = stats_snapshot;
                if !newly_closed.is_empty() && inner.closed_connections_capacity > 0 {
                    let ring = Arc::make_mut(&mut activity.closed_connections);
                    for item in newly_closed {
                        push_bounded(ring, item, inner.closed_connections_capacity);
                    }
                }
            });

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
        use verve_config::{ConfigManager, UsagePeriod};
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
        emit(100).await;
        emit(109).await;
        for _ in 0..2 {
            let h = history().await.unwrap();
            assert!(h.recording);
            assert_eq!(h.buckets.iter().map(|b| b.upload_bytes).sum::<u64>(), 9);
        }
        emit(150).await;
        bus.clear_usage_history().await.unwrap();
        assert!(history().await.unwrap().buckets.is_empty());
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
        bus.set_usage_recording(false).await.unwrap();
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
    async fn usage_reset_replaces_queue_and_discards_pending_bytes_and_gaps() {
        let hub = TelemetryHub::new(
            Arc::new(ScriptedTelemetryKernel::new(Vec::new())),
            Arc::new(SnapshotStore::default()),
        );
        let mut usage = hub.subscribe_usage().unwrap();
        let emit = |n| {
            hub.inner
                .usage
                .publish(&hub.inner.root_token, 1, 1000, Some((n, n)))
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
                .publish(&hub.inner.root_token, 1, 1000, Some((n, n)));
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
