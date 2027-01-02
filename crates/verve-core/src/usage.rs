//! Opt-in totals and bounded usage attribution from the existing connections stream.

use std::collections::BTreeMap;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicU64, Ordering},
};
use verve_config::UsageDimension;
use verve_kernel::ConnectionInfo;

use arc_swap::ArcSwapOption;
use tokio::sync::broadcast::{self, error::TryRecvError};
use tokio_util::sync::CancellationToken;

use crate::TelemetryLease;

const CAPACITY: usize = 256;
const BATCH_SECS: i64 = 60;

#[derive(Clone)]
struct Frame {
    generation: u64,
    at: i64,
    counters: Option<(u64, u64)>,
    details: Option<Arc<FrameDetails>>,
}

/// One non-overlapping batch of observed kernel counter increments.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageDelta {
    /// Kernel process generation of this batch.
    pub kernel_generation: u64,
    /// Last observation in the batch, in Unix seconds.
    pub observed_at_unix_secs: i64,
    /// Counted outgoing bytes.
    pub upload_bytes: u64,
    /// Counted incoming bytes.
    pub download_bytes: u64,
    /// Discontinuities, including the number of overwritten queue entries.
    pub gaps: u64,
}

/// Increments attributed to one sanitized name or the catch-all bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageAttribution {
    /// Normalized file name or domain. Missing, unsafe and excess labels use None.
    pub label: Option<String>,
    /// Observed outgoing bytes.
    pub upload_bytes: u64,
    /// Observed incoming bytes.
    pub download_bytes: u64,
}

/// Independent views of the same batch. Both dimensions can undercount brief connections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailedUsageDelta {
    /// Kernel totals, unaffected by the selected dimensions.
    pub totals: UsageDelta,
    /// Per-process increments when enabled.
    pub processes: Vec<UsageAttribution>,
    /// Per-domain increments when enabled.
    pub domains: Vec<UsageAttribution>,
}

impl From<DetailedUsageDelta> for UsageDelta {
    fn from(delta: DetailedUsageDelta) -> Self {
        delta.totals
    }
}

const MAX_NAMES: usize = 64;

#[derive(Default)]
struct Buckets(BTreeMap<Option<String>, (u64, u64)>);

impl Buckets {
    fn add(&mut self, mut label: Option<String>, up: u64, down: u64) {
        if up | down == 0 {
            return;
        }
        if self.0.len() >= MAX_NAMES
            && self.0.len() - usize::from(self.0.contains_key(&None)) >= MAX_NAMES
            && !self.0.contains_key(&label)
        {
            label = None;
        }
        let entry = self.0.entry(label).or_default();
        entry.0 = entry.0.saturating_add(up);
        entry.1 = entry.1.saturating_add(down);
    }

    fn merge(&mut self, sample: &Self, limits: (u64, u64)) {
        let sums = sample
            .0
            .values()
            .fold((0u128, 0u128), |(up, down), &(a, b)| {
                (up + u128::from(a), down + u128::from(b))
            });
        for (label, &(up, down)) in &sample.0 {
            self.add(
                label.clone(),
                if sums.0 <= u128::from(limits.0) {
                    up
                } else {
                    0
                },
                if sums.1 <= u128::from(limits.1) {
                    down
                } else {
                    0
                },
            );
        }
    }

    fn finish(&mut self) -> Vec<UsageAttribution> {
        std::mem::take(&mut self.0)
            .into_iter()
            .map(|(label, (upload_bytes, download_bytes))| UsageAttribution {
                label,
                upload_bytes,
                download_bytes,
            })
            .collect()
    }
}

#[derive(Default)]
struct Details {
    processes: Buckets,
    domains: Buckets,
}

struct FrameDetails {
    policy: Weak<Channel>,
    rows: Details,
}

struct Channel {
    tx: broadcast::Sender<Frame>,
    processes: bool,
    domains: bool,
    last_ms: AtomicU64,
}

impl Channel {
    fn new(tx: broadcast::Sender<Frame>, processes: bool, domains: bool) -> Arc<Self> {
        Arc::new(Self {
            tx,
            processes,
            domains,
            last_ms: AtomicU64::new(0),
        })
    }

    fn attribute(
        self: &Arc<Self>,
        now_ms: u64,
        connections: &[ConnectionInfo],
        deltas: &[(u64, u64, bool)],
    ) -> Option<Arc<FrameDetails>> {
        if !self.processes && !self.domains {
            return None;
        }
        let previous = self.last_ms.swap(now_ms, Ordering::Relaxed);
        if previous == 0 || now_ms < previous || connections.is_empty() {
            return None;
        }
        let mut rows = Details::default();
        for (conn, &(up, down, new)) in connections.iter().zip(deltas) {
            if up | down == 0
                || (new && !(previous < conn.start_unix_ms && conn.start_unix_ms <= now_ms))
            {
                continue;
            }
            if self.processes {
                let name = &conn.process;
                let label = UsageDimension::Process
                    .accepts_label(name)
                    .then(|| name.to_ascii_lowercase());
                rows.processes.add(label, up, down);
            }
            if self.domains {
                let host = conn.host.strip_suffix('.').unwrap_or(&conn.host);
                let label = UsageDimension::Domain
                    .accepts_label(host)
                    .then(|| host.to_ascii_lowercase());
                rows.domains.add(label, up, down);
            }
        }
        Some(Arc::new(FrameDetails {
            policy: Arc::downgrade(self),
            rows,
        }))
    }
}

/// Only a subscribed recorder allocates a queue.
#[derive(Default, Clone)]
pub(crate) struct UsageFeed(Arc<ArcSwapOption<Channel>>);

impl UsageFeed {
    pub(crate) fn subscribe(
        &self,
        acquire: impl FnOnce() -> TelemetryLease,
    ) -> Option<UsageSubscription> {
        let (tx, rx) = broadcast::channel(CAPACITY);
        let channel = Channel::new(tx, false, false);
        let prev = self
            .0
            .compare_and_swap(&None::<Arc<Channel>>, Some(channel.clone()));
        if prev.is_some() {
            return None;
        }
        Some(UsageSubscription {
            feed: Some(self.clone()),
            channel,
            rx,
            accumulator: Accumulator::default(),
            _lease: acquire(),
        })
    }

    pub(crate) fn publish(
        &self,
        cancel: &CancellationToken,
        generation: u64,
        now_ms: u64,
        counters: Option<(u64, u64)>,
        connections: &[ConnectionInfo],
        deltas: &[(u64, u64, bool)],
    ) {
        if let Some(channel) = self.0.load().as_ref()
            && !cancel.is_cancelled()
        {
            let details = channel.attribute(now_ms, connections, deltas);
            if cancel.is_cancelled() {
                return;
            }
            let _ = channel.tx.send(Frame {
                details,
                generation,
                at: (now_ms / 1000) as i64,
                counters,
            });
        }
    }
}

/// The sole recorder for a hub. Dropping it discards pending samples and releases its lease.
#[must_use = "keep the subscription alive to record usage"]
pub struct UsageSubscription {
    feed: Option<UsageFeed>,
    channel: Arc<Channel>,
    rx: broadcast::Receiver<Frame>,
    accumulator: Accumulator,
    _lease: TelemetryLease,
}

impl Drop for UsageSubscription {
    fn drop(&mut self) {
        self.detach();
    }
}

impl UsageSubscription {
    fn detach(&mut self) {
        if let Some(feed) = self.feed.take() {
            feed.0.store(None);
        }
    }

    /// Set the permitted dimensions, preserving counter continuity. Flush first to retain
    /// any outstanding details collected under the previous permissions.
    pub fn set_details(&mut self, processes: bool, domains: bool) {
        if self.channel.processes == processes && self.channel.domains == domains {
            return;
        }
        self.accumulator.details = Details::default();
        self.replace_channel(Channel::new(self.channel.tx.clone(), processes, domains));
    }

    fn replace_channel(&mut self, channel: Arc<Channel>) {
        if let Some(feed) = &self.feed {
            feed.0.store(Some(channel.clone()));
            self.channel = channel;
        }
    }

    /// Drain complete batches without waiting for a frame. Poll at least once per minute.
    pub fn take_ready(&mut self) -> Vec<UsageDelta> {
        self.drain()
    }

    /// Drain complete batches with permitted attribution.
    pub fn take_ready_detailed(&mut self) -> Vec<DetailedUsageDelta> {
        self.drain()
    }

    fn drain<T: From<DetailedUsageDelta>>(&mut self) -> Vec<T> {
        let mut batches = Vec::new();
        // Allow one lag notification followed by a full queue.
        for _ in 0..=CAPACITY {
            match self.rx.try_recv() {
                Ok(mut frame) => {
                    if frame.details.as_ref().is_some_and(|details| {
                        details.policy.as_ptr() != Arc::as_ptr(&self.channel)
                    }) {
                        frame.details = None;
                    }
                    self.accumulator.record(frame, &mut batches);
                }
                Err(TryRecvError::Lagged(n)) => self.accumulator.lagged(n),
                Err(TryRecvError::Closed | TryRecvError::Empty) => break,
            }
        }
        batches
    }

    /// Discard all queued samples, partial batches and gaps, then establish a fresh baseline.
    pub fn reset(&mut self) {
        let (tx, rx) = broadcast::channel(CAPACITY);
        self.replace_channel(Channel::new(
            tx,
            self.channel.processes,
            self.channel.domains,
        ));
        self.rx = rx;
        self.accumulator = Accumulator::default();
    }

    /// Include the partial batch, keeping the current baseline for the next sample.
    pub fn flush(&mut self) -> Vec<UsageDelta> {
        let mut batches = self.take_ready();
        self.accumulator.flush(&mut batches);
        batches
    }

    /// Include the partial batch with attribution and keep the current baseline.
    pub fn flush_detailed(&mut self) -> Vec<DetailedUsageDelta> {
        let mut batches = self.take_ready_detailed();
        self.accumulator.flush(&mut batches);
        batches
    }

    /// Detach, drain the final attributed batches and release the lease.
    pub fn finish_detailed(mut self) -> Vec<DetailedUsageDelta> {
        self.detach();
        self.flush_detailed()
    }

    /// Stop recording, return all queued and partial batches, then release the stream lease.
    pub fn finish(mut self) -> Vec<UsageDelta> {
        self.detach();
        self.flush()
    }
}

#[derive(Clone, Copy)]
struct Baseline {
    generation: u64,
    at: i64,
    upload: Option<u64>,
    download: Option<u64>,
}

// A missing counter may be reported as zero. Rebase at the next positive reading.
fn direction(last: Option<u64>, current: u64) -> (Option<u64>, u64, bool) {
    match last {
        Some(prev) if current >= prev => (Some(current), current - prev, false),
        prev => ((current != 0).then_some(current), 0, prev.is_some()),
    }
}

#[derive(Default)]
struct Accumulator {
    baseline: Option<Baseline>,
    pending: Option<UsageDelta>,
    details: Details,
    started: i64,
    lost: u64,
}

impl Accumulator {
    fn lagged(&mut self, n: u64) {
        self.baseline = None;
        self.lost = self.lost.saturating_add(n);
    }

    fn flush(&mut self, output: &mut Vec<impl From<DetailedUsageDelta>>) {
        if let Some(batch) = self.pending.take()
            && (batch.upload_bytes | batch.download_bytes | batch.gaps) != 0
        {
            output.push(
                DetailedUsageDelta {
                    totals: batch,
                    processes: self.details.processes.finish(),
                    domains: self.details.domains.finish(),
                }
                .into(),
            );
        }
    }

    fn record(&mut self, frame: Frame, output: &mut Vec<impl From<DetailedUsageDelta>>) {
        let previous = self.baseline.take();
        let mut gaps = std::mem::take(&mut self.lost);
        let mut bytes = (0, 0);
        if let Some((up, down)) = frame.counters {
            let mut next = Baseline {
                generation: frame.generation,
                at: frame.at,
                upload: Some(up),
                download: Some(down),
            };
            if let Some(last) = previous {
                if last.generation != frame.generation || frame.at < last.at {
                    gaps = gaps.saturating_add(1);
                } else {
                    let (upload, sent, up_gap) = direction(last.upload, up);
                    let (download, received, down_gap) = direction(last.download, down);
                    next.upload = upload;
                    next.download = download;
                    bytes = (sent, received);
                    if up_gap || down_gap || frame.at - last.at > BATCH_SECS {
                        gaps = gaps.saturating_add(1);
                    }
                }
            }
            self.baseline = Some(next);
        } else if previous.is_some() {
            gaps = gaps.saturating_add(1);
        }
        if self.pending.is_some_and(|p| {
            frame.generation != p.kernel_generation
                || frame.at < p.observed_at_unix_secs
                || frame.at / 3600 != p.observed_at_unix_secs / 3600
        }) {
            self.flush(output);
        }
        if let Some(details) = frame.details
            && bytes != (0, 0)
        {
            self.details.processes.merge(&details.rows.processes, bytes);
            self.details.domains.merge(&details.rows.domains, bytes);
        }
        let batch = self.pending.get_or_insert_with(|| {
            self.started = previous
                .filter(|f| f.generation == frame.generation && f.at <= frame.at)
                .map_or(frame.at, |f| f.at);
            UsageDelta {
                kernel_generation: frame.generation,
                ..UsageDelta::default()
            }
        });
        batch.observed_at_unix_secs = frame.at;
        batch.upload_bytes = batch.upload_bytes.saturating_add(bytes.0);
        batch.download_bytes = batch.download_bytes.saturating_add(bytes.1);
        batch.gaps = batch.gaps.saturating_add(gaps);
        if frame.at - self.started >= BATCH_SECS || frame.counters.is_none() {
            self.flush(output);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(generation: u64, at: i64, up: u64, down: u64) -> Frame {
        Frame {
            generation,
            at,
            counters: Some((up, down)),
            details: None,
        }
    }

    fn collect(frames: impl IntoIterator<Item = Frame>) -> Vec<UsageDelta> {
        let mut agg = Accumulator::default();
        let mut output = Vec::new();
        for frame in frames {
            agg.record(frame, &mut output);
        }
        agg.flush(&mut output);
        output
    }

    #[test]
    fn samples_split_at_minutes_and_utc_hours_without_double_counting() {
        let frames = (0..=171).map(|n| sample(1, 3500 + n, 9000 + n as u64, 27000 + 3 * n as u64));
        let batches = collect(frames);
        assert_eq!(
            batches
                .iter()
                .map(|d| (d.observed_at_unix_secs, d.upload_bytes))
                .collect::<Vec<_>>(),
            [(3560, 60), (3599, 39), (3659, 60), (3671, 12)]
        );
        assert_eq!(batches.iter().map(|d| d.download_bytes).sum::<u64>(), 513);
        assert!(batches.iter().all(|d| d.gaps == 0));
    }

    #[test]
    fn duplicate_frames_and_single_samples_never_emit_lifetime_totals() {
        let first = sample(1, 40, 100, 700);
        assert!(collect([first.clone(), first, sample(1, 100, 100, 700)]).is_empty());
    }

    #[test]
    fn generation_and_clock_changes_rebase_and_mark_gaps() {
        let result = collect([
            sample(1, 100, 100, 200),
            sample(1, 104, 111, 215),
            sample(2, 105, 1000, 2000),
            sample(2, 107, 1005, 2010),
            sample(2, 95, 1200, 2500),
            sample(2, 97, 1202, 2508),
        ]);
        assert_eq!(
            result
                .iter()
                .map(|d| (
                    d.kernel_generation,
                    d.upload_bytes,
                    d.download_bytes,
                    d.gaps
                ))
                .collect::<Vec<_>>(),
            [(1, 11, 15, 0), (2, 5, 10, 1), (2, 2, 8, 1)]
        );
    }

    #[test]
    fn transient_zero_counters_and_regression_do_not_replay_earlier_bytes() {
        let result = collect([
            sample(1, 1, 100, 400),
            sample(1, 2, 0, 0),
            sample(1, 3, 0, 0),
            sample(1, 4, 101, 420),
            sample(1, 5, 102, 421),
            sample(1, 6, 3, 6),
            sample(1, 7, 5, 9),
        ]);
        assert_eq!(result.len(), 1);
        assert_eq!(
            (
                result[0].upload_bytes,
                result[0].download_bytes,
                result[0].gaps
            ),
            (3, 4, 2)
        );
    }

    #[test]
    fn one_missing_counter_preserves_the_other_direction() {
        let result = collect([
            sample(1, 1, 100, 400),
            sample(1, 2, 0, 405),
            sample(1, 3, 0, 410),
            sample(1, 4, 110, 415),
            sample(1, 5, 112, 420),
        ]);
        assert_eq!(result.len(), 1);
        assert_eq!(
            (
                result[0].upload_bytes,
                result[0].download_bytes,
                result[0].gaps
            ),
            (2, 20, 1)
        );
    }

    #[test]
    fn disconnection_rebases_but_long_sample_intervals_keep_known_bytes() {
        let result = collect([
            sample(1, 0, 10, 20),
            Frame {
                generation: 1,
                at: 1,
                counters: None,
                details: None,
            },
            sample(1, 2, 1000, 2000),
            sample(1, 100, 1012, 2034),
        ]);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].gaps, 1);
        assert_eq!(
            (
                result[1].upload_bytes,
                result[1].download_bytes,
                result[1].gaps
            ),
            (12, 34, 1)
        );
    }
}
