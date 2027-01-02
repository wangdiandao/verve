//! Headless session-scoped per-process and per-domain connection traffic aggregator.
//!
//! Runs exclusively inside [`crate::TelemetryHub`] on the existing `TelemetryKind::Connections`
//! stream (zero extra WebSocket connections or leases). Bytes are accumulated incrementally per
//! frame so short-lived connections that disappear on the next tick never lose their cumulative
//! traffic totals, while hard bucket caps with inactive-LRU eviction bound resident memory.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use verve_kernel::ConnectionInfo;

/// Hard upper bound on tracked process buckets per active session.
pub const MAX_PROCESS_BUCKETS: usize = 512;

/// Hard upper bound on tracked domain/host buckets per active session.
pub const MAX_DOMAIN_BUCKETS: usize = 1024;

/// Maximum number of distinct outbound policies tracked per bucket for dominant policy selection.
const MAX_POLICIES_PER_BUCKET: usize = 16;

/// Sentinel normalized key used when a connection reports an empty process name.
pub const UNKNOWN_PROCESS_KEY: &str = "";

/// Aggregated traffic metrics for one normalized process or domain/host bucket.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TrafficBucket {
    /// Normalized lowercase aggregation key (`""` for unknown process).
    pub key: String,
    /// Human-readable display label (first observed casing for process; `""` for unknown process).
    pub label: String,
    /// Number of currently active connections belonging to this bucket on the latest frame.
    pub active_connections: u32,
    /// Total distinct connections observed in this bucket since the aggregator started/reset.
    pub total_connections: u64,
    /// Aggregate instantaneous upload rate (bytes/sec) across active connections in this bucket.
    pub upload_bps: u64,
    /// Aggregate instantaneous download rate (bytes/sec) across active connections in this bucket.
    pub download_bps: u64,
    /// Cumulative uploaded bytes across active and closed connections in this bucket.
    pub upload_bytes: u64,
    /// Cumulative downloaded bytes across active and closed connections in this bucket.
    pub download_bytes: u64,
    /// Dominant outbound policy/group (e.g. `"Proxy"`, `"DIRECT"`, `"REJECT"`) by traffic weight.
    pub primary_policy: String,
    /// Representative matched rule summary (`"KIND (payload)"` or `"KIND"`) for the dominant policy.
    pub primary_rule: String,
    /// Sample full executable path captured for process buckets, if reported by the kernel.
    #[serde(default)]
    pub sample_process_path: Option<String>,
    /// Sample destination IP captured for domain buckets, if reported by the kernel.
    #[serde(default)]
    pub sample_dest_ip: Option<String>,
    /// Last wall-clock Unix timestamp (ms) at which this bucket had an active connection.
    pub last_seen_unix_ms: u64,
}

impl TrafficBucket {
    /// Returns aggregate instantaneous throughput (`download_bps + upload_bps`).
    #[must_use]
    pub const fn total_bps(&self) -> u64 {
        self.download_bps.saturating_add(self.upload_bps)
    }

    /// Returns cumulative traffic volume (`download_bytes + upload_bytes`).
    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.download_bytes.saturating_add(self.upload_bytes)
    }
}

/// Immutable per-session aggregated traffic snapshot published on [`crate::ActivitySlice`].
///
/// Both `by_process` and `by_domain` are pre-sorted descending by instantaneous throughput, then
/// cumulative traffic volume, then lexicographically by normalized key.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConnectionStatsSnapshot {
    /// Aggregated traffic buckets grouped by normalized process name.
    pub by_process: Vec<TrafficBucket>,
    /// Aggregated traffic buckets grouped by normalized domain/host (fallback destination IP).
    pub by_domain: Vec<TrafficBucket>,
    /// Unix epoch timestamp (seconds) when the current aggregation session began or was last reset.
    pub started_at_unix_secs: i64,
    /// Total cumulative uploaded bytes observed across all connections in this session.
    pub total_upload_bytes: u64,
    /// Total cumulative downloaded bytes observed across all connections in this session.
    pub total_download_bytes: u64,
}

impl ConnectionStatsSnapshot {
    /// Returns `true` when no buckets or traffic totals are recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_process.is_empty()
            && self.by_domain.is_empty()
            && self.total_upload_bytes == 0
            && self.total_download_bytes == 0
    }
}

#[derive(Debug, Clone, Default)]
struct PolicyWeight {
    bytes: u64,
    hits: u64,
    sample_rule: String,
}

#[derive(Debug, Clone)]
struct BucketAccum {
    key: String,
    label: String,
    active_connections: u32,
    total_connections: u64,
    upload_bps: u64,
    download_bps: u64,
    upload_bytes: u64,
    download_bytes: u64,
    policies: HashMap<String, PolicyWeight>,
    sample_process_path: Option<String>,
    sample_dest_ip: Option<String>,
    last_seen_unix_ms: u64,
}

impl BucketAccum {
    fn new(key: String, label: String, now_unix_ms: u64) -> Self {
        Self {
            key,
            label,
            active_connections: 0,
            total_connections: 0,
            upload_bps: 0,
            download_bps: 0,
            upload_bytes: 0,
            download_bytes: 0,
            policies: HashMap::new(),
            sample_process_path: None,
            sample_dest_ip: None,
            last_seen_unix_ms: now_unix_ms,
        }
    }

    fn reset_frame_active(&mut self) {
        self.active_connections = 0;
        self.upload_bps = 0;
        self.download_bps = 0;
    }

    #[allow(clippy::too_many_arguments)]
    fn record_connection(
        &mut self,
        conn: &ConnectionInfo,
        dup: u64,
        ddown: u64,
        is_new: bool,
        now_unix_ms: u64,
        capture_process_path: bool,
        capture_dest_ip: bool,
    ) {
        self.active_connections = self.active_connections.saturating_add(1);
        if is_new {
            self.total_connections = self.total_connections.saturating_add(1);
        }
        self.total_connections = self
            .total_connections
            .max(u64::from(self.active_connections));
        self.upload_bps = self.upload_bps.saturating_add(conn.upload_bps);
        self.download_bps = self.download_bps.saturating_add(conn.download_bps);
        self.upload_bytes = self.upload_bytes.saturating_add(dup);
        self.download_bytes = self.download_bytes.saturating_add(ddown);
        self.last_seen_unix_ms = now_unix_ms;

        if capture_process_path && self.sample_process_path.is_none() {
            let path = conn.process_path.trim();
            if !path.is_empty() {
                self.sample_process_path = Some(path.to_owned());
            }
        }
        if capture_dest_ip
            && self.sample_dest_ip.is_none()
            && let Some(ip) = conn
                .destination_ip
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            self.sample_dest_ip = Some(ip.to_owned());
        }

        let policy = primary_policy_from_chains(&conn.chains);
        if !policy.is_empty() {
            let delta_total = dup.saturating_add(ddown);
            if let Some(entry) = self.policies.get_mut(policy) {
                entry.bytes = entry.bytes.saturating_add(delta_total);
                if is_new || entry.hits == 0 {
                    entry.hits = entry.hits.saturating_add(1);
                }
                if entry.sample_rule.is_empty() {
                    entry.sample_rule = format_rule_summary(conn);
                }
            } else if self.policies.len() < MAX_POLICIES_PER_BUCKET {
                self.policies.insert(
                    policy.to_owned(),
                    PolicyWeight {
                        bytes: delta_total,
                        hits: 1,
                        sample_rule: format_rule_summary(conn),
                    },
                );
            }
        }
    }

    fn to_bucket(&self) -> TrafficBucket {
        let (primary_policy, primary_rule) = self
            .policies
            .iter()
            .max_by(|(a_name, a), (b_name, b)| {
                a.bytes
                    .cmp(&b.bytes)
                    .then_with(|| a.hits.cmp(&b.hits))
                    .then_with(|| b_name.cmp(a_name))
            })
            .map_or_else(
                || (String::new(), String::new()),
                |(name, weight)| (name.clone(), weight.sample_rule.clone()),
            );

        TrafficBucket {
            key: self.key.clone(),
            label: self.label.clone(),
            active_connections: self.active_connections,
            total_connections: self.total_connections,
            upload_bps: self.upload_bps,
            download_bps: self.download_bps,
            upload_bytes: self.upload_bytes,
            download_bytes: self.download_bytes,
            primary_policy,
            primary_rule,
            sample_process_path: self.sample_process_path.clone(),
            sample_dest_ip: self.sample_dest_ip.clone(),
            last_seen_unix_ms: self.last_seen_unix_ms,
        }
    }
}

/// Session-scoped incremental traffic aggregator maintained by [`crate::TelemetryHub`].
#[derive(Debug, Default)]
pub struct ConnectionAggregator {
    by_process: HashMap<String, BucketAccum>,
    by_domain: HashMap<String, BucketAccum>,
    started_at_unix_secs: i64,
    total_upload_bytes: u64,
    total_download_bytes: u64,
    max_process_buckets: usize,
    max_domain_buckets: usize,
}

impl ConnectionAggregator {
    /// Creates an empty [`ConnectionAggregator`] with default bucket limits (`512` / `1024`).
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(MAX_PROCESS_BUCKETS, MAX_DOMAIN_BUCKETS)
    }

    /// Creates an empty [`ConnectionAggregator`] with explicit process and domain bucket caps.
    #[must_use]
    pub fn with_limits(max_process_buckets: usize, max_domain_buckets: usize) -> Self {
        Self {
            by_process: HashMap::new(),
            by_domain: HashMap::new(),
            started_at_unix_secs: 0,
            total_upload_bytes: 0,
            total_download_bytes: 0,
            max_process_buckets,
            max_domain_buckets,
        }
    }

    /// Ingests one `/connections` frame together with per-connection byte deltas `(dup, ddown, is_new)`.
    ///
    /// `deltas` must align 1:1 with `connections` (produced during `prev_conns` diffing so
    /// newly observed connections contribute their initial byte counts and continuing connections
    /// contribute only their positive delta since the previous frame).
    pub fn ingest_frame(
        &mut self,
        connections: &[ConnectionInfo],
        deltas: &[(u64, u64, bool)],
        now_unix_ms: u64,
    ) {
        if self.started_at_unix_secs == 0 {
            self.started_at_unix_secs = (now_unix_ms / 1_000) as i64;
        }

        let mut processes = FrameBuckets::new(&mut self.by_process, self.max_process_buckets);
        let mut domains = FrameBuckets::new(&mut self.by_domain, self.max_domain_buckets);

        for (conn, &(dup, ddown, is_new)) in connections.iter().zip(deltas.iter()) {
            self.total_upload_bytes = self.total_upload_bytes.saturating_add(dup);
            self.total_download_bytes = self.total_download_bytes.saturating_add(ddown);

            let process = conn.process.trim();
            let key = if process.is_empty() {
                UNKNOWN_PROCESS_KEY
            } else {
                process
            };
            if let Some(bucket) = processes.get(key, Some(process), now_unix_ms) {
                bucket.record_connection(conn, dup, ddown, is_new, now_unix_ms, true, false);
            }

            if let Some(domain) = domain_label(conn)
                && let Some(bucket) = domains.get(domain, None, now_unix_ms)
            {
                bucket.record_connection(conn, dup, ddown, is_new, now_unix_ms, false, true);
            }
        }
    }

    /// Produces a pre-sorted immutable [`ConnectionStatsSnapshot`] for UI consumption.
    #[must_use]
    pub fn snapshot(&self) -> ConnectionStatsSnapshot {
        let mut by_process: Vec<TrafficBucket> = self
            .by_process
            .values()
            .map(BucketAccum::to_bucket)
            .collect();
        let mut by_domain: Vec<TrafficBucket> = self
            .by_domain
            .values()
            .map(BucketAccum::to_bucket)
            .collect();
        by_process.sort_by(compare_bucket_default);
        by_domain.sort_by(compare_bucket_default);
        ConnectionStatsSnapshot {
            by_process,
            by_domain,
            started_at_unix_secs: self.started_at_unix_secs,
            total_upload_bytes: self.total_upload_bytes,
            total_download_bytes: self.total_download_bytes,
        }
    }

    /// Resets accumulated counters and buckets while stamping a new session baseline timestamp.
    pub fn reset(&mut self, now_unix_secs: i64) {
        self.by_process.clear();
        self.by_domain.clear();
        self.total_upload_bytes = 0;
        self.total_download_bytes = 0;
        self.started_at_unix_secs = now_unix_secs;
    }

    /// Releases all buckets and zeroes totals (used when the last `Connections` lease drops).
    pub fn clear(&mut self) {
        self.by_process.clear();
        self.by_domain.clear();
        self.by_process.shrink_to_fit();
        self.by_domain.shrink_to_fit();
        self.total_upload_bytes = 0;
        self.total_download_bytes = 0;
        self.started_at_unix_secs = 0;
    }
}

/// Once a bucket becomes active it stays active for the rest of this frame.
/// Only inactive entries can be evicted, and their ranking stays fixed until use.
struct FrameBuckets<'a> {
    map: &'a mut HashMap<String, BucketAccum>,
    limit: usize,
    victims: Option<Vec<(u64, u64, String)>>,
}

impl<'a> FrameBuckets<'a> {
    fn new(map: &'a mut HashMap<String, BucketAccum>, limit: usize) -> Self {
        for bucket in map.values_mut() {
            bucket.reset_frame_active();
        }
        Self {
            map,
            limit,
            victims: None,
        }
    }

    fn get(&mut self, raw: &str, label: Option<&str>, now: u64) -> Option<&mut BucketAccum> {
        if self.limit == 0 {
            return None;
        }
        let normalized;
        let key = if raw.bytes().any(|b| b.is_ascii_uppercase()) {
            normalized = raw.to_ascii_lowercase();
            normalized.as_str()
        } else {
            raw
        };
        if self.map.contains_key(key) {
            return self.map.get_mut(key);
        }
        if self.map.len() >= self.limit {
            let victims = self.victims.get_or_insert_with(|| {
                let mut inactive: Vec<_> = self
                    .map
                    .values()
                    .filter(|b| b.active_connections == 0)
                    .map(|b| {
                        (
                            b.last_seen_unix_ms,
                            b.upload_bytes.saturating_add(b.download_bytes),
                            b.key.clone(),
                        )
                    })
                    .collect();
                inactive.sort_unstable_by(|a, b| b.cmp(a));
                inactive
            });
            loop {
                let (_, _, name) = victims.pop()?;
                if self
                    .map
                    .get(&name)
                    .is_some_and(|b| b.active_connections == 0)
                {
                    self.map.remove(&name);
                    break;
                }
            }
        }
        Some(self.map.entry(key.to_owned()).or_insert_with(|| {
            BucketAccum::new(key.to_owned(), label.unwrap_or(key).to_owned(), now)
        }))
    }
}

fn domain_label(conn: &ConnectionInfo) -> Option<&str> {
    let raw = if !conn.sniff_host.trim().is_empty() {
        conn.sniff_host.trim()
    } else if !conn.host.trim().is_empty() {
        conn.host.trim()
    } else {
        conn.destination_ip
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?
    };
    let normalized = raw.trim_end_matches('.');
    (!normalized.is_empty()).then_some(normalized)
}

fn primary_policy_from_chains(chains: &[String]) -> &str {
    // Mihomo orders chains from leaf outbound to top selector group; prefer the last (top-level)
    // policy/group name when multiple entries exist, falling back to the only entry.
    chains
        .last()
        .or_else(|| chains.first())
        .map(String::as_str)
        .map(str::trim)
        .unwrap_or("")
}

fn format_rule_summary(conn: &ConnectionInfo) -> String {
    let kind = conn.rule.trim();
    let payload = conn.rule_payload.trim();
    match (kind.is_empty(), payload.is_empty()) {
        (true, true) => String::new(),
        (false, true) => kind.to_owned(),
        (true, false) => payload.to_owned(),
        (false, false) => format!("{kind} ({payload})"),
    }
}

fn compare_bucket_default(a: &TrafficBucket, b: &TrafficBucket) -> std::cmp::Ordering {
    b.total_bps()
        .cmp(&a.total_bps())
        .then_with(|| b.total_bytes().cmp(&a.total_bytes()))
        .then_with(|| b.active_connections.cmp(&a.active_connections))
        .then_with(|| a.key.cmp(&b.key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn sample_conn(
        id: &str,
        process: &str,
        host: &str,
        sniff_host: &str,
        dest_ip: Option<&str>,
        up: u64,
        down: u64,
        policy: &str,
    ) -> ConnectionInfo {
        ConnectionInfo {
            id: id.into(),
            host: host.into(),
            sniff_host: sniff_host.into(),
            destination_ip: dest_ip.map(str::to_owned),
            destination_port: Some(443),
            source_ip: "127.0.0.1".into(),
            source_port: "50000".into(),
            network: "tcp".into(),
            conn_type: "HTTP".into(),
            chains: vec!["hk-01".into(), policy.into()],
            rule: "DOMAIN-SUFFIX".into(),
            rule_payload: "github.com".into(),
            process: process.into(),
            process_path: if process.is_empty() {
                String::new()
            } else {
                format!(r"C:\Program Files\{process}")
            },
            upload_bytes: up,
            download_bytes: down,
            upload_bps: up / 2,
            download_bps: down / 2,
            start_unix_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn incremental_accumulation_preserves_short_lived_connections_and_merges_process_case() {
        let mut agg = ConnectionAggregator::new();

        // Frame 1: Chrome.exe (short-lived) + chrome.exe (continuing) + unknown process
        let f1 = vec![
            sample_conn(
                "c1",
                "Chrome.exe",
                "api.github.com.",
                "",
                Some("140.82.114.6"),
                100,
                400,
                "Proxy",
            ),
            sample_conn(
                "c2",
                "chrome.exe",
                "raw.example.com",
                "cdn.github.com.",
                Some("140.82.114.7"),
                50,
                200,
                "Proxy",
            ),
            sample_conn("c3", "  ", "", "", Some("1.1.1.1"), 30, 70, "DIRECT"),
        ];
        agg.ingest_frame(
            &f1,
            &[(100, 400, true), (50, 200, true), (30, 70, true)],
            10_000,
        );

        // Frame 2: c1 closed! c2 continues with +25 up / +100 down; c3 closed.
        let mut c2_next = f1[1].clone();
        c2_next.upload_bytes = 75;
        c2_next.download_bytes = 300;
        c2_next.upload_bps = 25;
        c2_next.download_bps = 100;
        agg.ingest_frame(&[c2_next], &[(25, 100, false)], 11_000);

        let snap = agg.snapshot();
        assert_eq!(snap.total_upload_bytes, 205);
        assert_eq!(snap.total_download_bytes, 770);
        assert_eq!(snap.by_process.len(), 2);

        let chrome = snap
            .by_process
            .iter()
            .find(|b| b.key == "chrome.exe")
            .unwrap();
        assert_eq!(chrome.label, "Chrome.exe");
        assert_eq!(chrome.active_connections, 1);
        assert_eq!(chrome.total_connections, 2);
        // Preserves c1's 100/400 even after c1 closed!
        assert_eq!(chrome.upload_bytes, 175);
        assert_eq!(chrome.download_bytes, 700);
        assert_eq!(chrome.upload_bps, 25);
        assert_eq!(chrome.download_bps, 100);
        assert_eq!(chrome.primary_policy, "Proxy");
        assert_eq!(
            chrome.sample_process_path.as_deref(),
            Some(r"C:\Program Files\Chrome.exe")
        );

        let unknown = snap
            .by_process
            .iter()
            .find(|b| b.key == UNKNOWN_PROCESS_KEY)
            .unwrap();
        assert_eq!(unknown.label, "");
        assert_eq!(unknown.active_connections, 0);
        assert_eq!(unknown.upload_bytes, 30);
        assert_eq!(unknown.download_bytes, 70);
        assert_eq!(unknown.primary_policy, "DIRECT");

        // Domain priority: sniff_host > host > destination_ip, trailing dots stripped.
        assert!(snap.by_domain.iter().any(|b| b.key == "api.github.com"));
        assert!(snap.by_domain.iter().any(|b| b.key == "cdn.github.com"));
        assert!(snap.by_domain.iter().any(|b| b.key == "1.1.1.1"));
        assert!(!snap.by_domain.iter().any(|b| b.key == "raw.example.com"));
    }

    #[test]
    fn overflow_skips_buckets_reactivated_after_eviction_order_was_built() {
        let mut agg = ConnectionAggregator::with_limits(3, 3);
        let frame =
            |keys: [&str; 3]| keys.map(|key| sample_conn(key, key, key, "", None, 1, 1, "DIRECT"));
        agg.ingest_frame(&frame(["a", "b", "c"]), &[(1, 1, true); 3], 1_000);
        // d evicts a by the name tie-breaker. b becomes active before e arrives.
        agg.ingest_frame(&frame(["d", "b", "e"]), &[(1, 1, true); 3], 2_000);
        let stats = agg.snapshot();
        for buckets in [stats.by_process, stats.by_domain] {
            assert_eq!(
                buckets.iter().map(|b| b.key.as_str()).collect::<Vec<_>>(),
                ["b", "d", "e"]
            );
            assert_eq!(buckets[0].upload_bytes, 2);
        }
    }

    #[test]
    fn bounded_caps_evict_oldest_inactive_buckets_and_reset_clears_state() {
        let mut agg = ConnectionAggregator::with_limits(2, 2);

        // Frame 1: two processes p1 (ts=1000) and p2 (ts=1000)
        let f1 = vec![
            sample_conn("1", "p1.exe", "d1.com", "", None, 10, 10, "Proxy"),
            sample_conn("2", "p2.exe", "d2.com", "", None, 10, 10, "Proxy"),
        ];
        agg.ingest_frame(&f1, &[(10, 10, true), (10, 10, true)], 1_000);

        // Frame 2: only p2 stays active (ts=2000), p1 becomes inactive (last_seen=1000).
        agg.ingest_frame(&[f1[1].clone()], &[(5, 5, false)], 2_000);

        // Frame 3: p3 arrives alongside active p2 -> p1 (inactive, oldest) is evicted; cap stays 2!
        let f3 = vec![
            f1[1].clone(),
            sample_conn("3", "p3.exe", "d3.com", "", None, 20, 20, "DIRECT"),
        ];
        agg.ingest_frame(&f3, &[(5, 5, false), (20, 20, true)], 3_000);

        let snap = agg.snapshot();
        assert_eq!(snap.by_process.len(), 2);
        assert!(snap.by_process.iter().any(|b| b.key == "p2.exe"));
        assert!(snap.by_process.iter().any(|b| b.key == "p3.exe"));
        assert!(!snap.by_process.iter().any(|b| b.key == "p1.exe"));

        // Frame 4: p2, p3, and p4 are ALL active simultaneously -> cap 2 holds; p4 bucket skipped
        // without crashing while global totals still account for p4's bytes.
        let f4 = vec![
            f1[1].clone(),
            f3[1].clone(),
            sample_conn("4", "p4.exe", "d4.com", "", None, 99, 1, "Proxy"),
        ];
        agg.ingest_frame(&f4, &[(0, 0, false), (0, 0, false), (99, 1, true)], 4_000);
        let snap4 = agg.snapshot();
        assert_eq!(snap4.by_process.len(), 2);
        assert_eq!(snap4.total_upload_bytes, 10 + 10 + 5 + 5 + 20 + 99);

        // Reset zeroes everything and sets fresh baseline timestamp.
        agg.reset(1_750_000_000);
        let reset_snap = agg.snapshot();
        assert!(reset_snap.is_empty());
        assert_eq!(reset_snap.started_at_unix_secs, 1_750_000_000);

        // Continuing active connections after reset (is_new = false) must never report
        // total_connections < active_connections.
        let post_reset = vec![
            sample_conn("2", "p2.exe", "d2.com", "", None, 100, 200, "Proxy"),
            sample_conn("2b", "p2.exe", "d2.com", "", None, 50, 50, "Proxy"),
        ];
        agg.ingest_frame(&post_reset, &[(10, 20, false), (5, 5, false)], 5_000);
        let snap_after = agg.snapshot();
        let p2_after = snap_after
            .by_process
            .iter()
            .find(|b| b.key == "p2.exe")
            .expect("p2 recreated after reset");
        assert_eq!(p2_after.active_connections, 2);
        assert_eq!(p2_after.total_connections, 2);
        assert!(p2_after.total_connections >= u64::from(p2_after.active_connections));
    }
}
