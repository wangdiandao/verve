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

        if should_clear_connections && !self.snapshots.snapshot().activity.connections.is_empty() {
            self.snapshots.publish_activity(|activity| {
                activity.connections = Arc::new(Vec::new());
            });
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

    /// Returns the active lease reference count for `kind`.
    pub fn ref_count(&self, kind: TelemetryKind) -> usize {
        self.inner.slots.lock().unwrap_or_else(|p| p.into_inner())[kind_index(kind)].ref_count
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
    let mut prev_conns: HashMap<String, (ConnectionInfo, Instant)> = HashMap::new();
    let mut pending_logs: Vec<LogEntry> = Vec::new();

    loop {
        if cancel.is_cancelled() {
            break;
        }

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
                            apply_telemetry_event(&inner, &cancel, event, &mut prev_conns)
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
    prev_conns: &mut HashMap<String, (ConnectionInfo, Instant)>,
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
            let mut next_conns = HashMap::with_capacity(connections.len());
            for conn in &mut connections {
                if let Some((prev_info, prev_at)) = prev_conns.remove(&conn.id) {
                    let elapsed = now.saturating_duration_since(prev_at).as_secs_f64();
                    if elapsed > 0.0 {
                        let dup = conn.upload_bytes.saturating_sub(prev_info.upload_bytes);
                        let ddown = conn.download_bytes.saturating_sub(prev_info.download_bytes);
                        conn.upload_bps = (dup as f64 / elapsed).round() as u64;
                        conn.download_bps = (ddown as f64 / elapsed).round() as u64;
                    }
                }
                next_conns.insert(conn.id.clone(), (conn.clone(), now));
            }

            let mut newly_closed: Vec<ClosedConnectionInfo> = Vec::new();
            if !prev_conns.is_empty() && inner.closed_connections_capacity > 0 {
                let closed_at = now_unix_ms();
                newly_closed.reserve(prev_conns.len());
                for (_, (mut closed_info, _)) in prev_conns.drain() {
                    closed_info.upload_bps = 0;
                    closed_info.download_bps = 0;
                    newly_closed.push(ClosedConnectionInfo {
                        info: closed_info,
                        closed_unix_ms: closed_at,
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

            inner.snapshots.publish_activity(|activity| {
                activity.connections = Arc::new(connections);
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
