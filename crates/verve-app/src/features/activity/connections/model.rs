//! Pure data models, filtering, sorting, and quick-rule candidate generation for Connections.

use std::net::IpAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use verve_core::kernel::ConnectionInfo;
use verve_core::{ClosedConnectionInfo, TrafficBucket};

use super::super::{cmp_ignore_case, contains_ignore_case, prepare_search_needle};

/// Common two-label public suffixes used to avoid collapsing domains like `api.example.co.uk`
/// into `co.uk`.
const COMPOUND_PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk", "org.uk", "ac.uk", "gov.uk", "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn",
    "com.hk", "com.tw", "org.tw", "com.au", "net.au", "org.au", "co.jp", "ne.jp", "or.jp",
    "com.sg", "co.kr", "com.br", "co.in",
];

/// Sub-mode toggled inside the Connections tab (`Active`, `ByProcess`, `ByDomain`, `Closed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionsViewMode {
    /// Live active connections reported by Mihomo.
    #[default]
    Active,
    /// Session-scoped aggregated traffic statistics grouped by normalized process name.
    ByProcess,
    /// Session-scoped aggregated traffic statistics grouped by normalized domain/host.
    ByDomain,
    /// Bounded ring buffer of recently closed connections (up to 200 entries).
    Closed,
}

impl ConnectionsViewMode {
    /// Returns the stable string identifier for UI selection controls.
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::ByProcess => "process",
            Self::ByDomain => "domain",
            Self::Closed => "closed",
        }
    }

    /// Parses a [`ConnectionsViewMode`] from its stable string identifier.
    pub fn from_id_str(id: &str) -> Self {
        match id {
            "process" => Self::ByProcess,
            "domain" => Self::ByDomain,
            "closed" => Self::Closed,
            _ => Self::Active,
        }
    }

    /// Returns `true` for aggregated traffic views (`ByProcess` or `ByDomain`).
    pub const fn is_stats(self) -> bool {
        matches!(self, Self::ByProcess | Self::ByDomain)
    }
}

/// Sortable column in the aggregated By Process / By Domain traffic tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatsSortColumn {
    /// Sort alphabetically by display label (case-insensitive).
    Name,
    /// Sort by current active connection count.
    ActiveCount,
    /// Sort by aggregate instantaneous throughput (`download_bps + upload_bps`).
    Rate,
    /// Sort by cumulative session traffic volume (`download_bytes + upload_bytes`).
    #[default]
    Total,
}

impl StatsSortColumn {
    /// Returns the default sort direction when first activating this column.
    pub const fn default_direction(self) -> SortDirection {
        match self {
            Self::Name => SortDirection::Ascending,
            Self::ActiveCount | Self::Rate | Self::Total => SortDirection::Descending,
        }
    }
}

/// Transport protocol filter applied to active connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProtocolFilter {
    /// Include all transport protocols.
    #[default]
    All,
    /// Include only TCP connections (`network == "tcp"`, case-insensitive).
    Tcp,
    /// Include only UDP connections (`network == "udp"`, case-insensitive).
    Udp,
}

impl ProtocolFilter {
    /// Returns the stable string identifier for UI selection controls.
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }

    /// Parses a [`ProtocolFilter`] from its stable string identifier.
    pub fn from_id_str(id: &str) -> Self {
        match id {
            "tcp" => Self::Tcp,
            "udp" => Self::Udp,
            _ => Self::All,
        }
    }

    /// Returns `true` when `network` matches this filter.
    pub fn matches(self, network: &str) -> bool {
        match self {
            Self::All => true,
            Self::Tcp => network.eq_ignore_ascii_case("tcp"),
            Self::Udp => network.eq_ignore_ascii_case("udp"),
        }
    }
}

/// Sortable column in the live connections table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionSortColumn {
    /// Sort by effective display host (alphabetical, case-insensitive).
    Host,
    /// Sort by aggregate instantaneous throughput (`download_bps + upload_bps`).
    #[default]
    Rate,
    /// Sort by cumulative traffic (`download_bytes + upload_bytes`).
    Total,
    /// Sort by elapsed connection duration.
    Duration,
}

impl ConnectionSortColumn {
    /// Returns the default sort direction when first activating this column.
    pub const fn default_direction(self) -> SortDirection {
        match self {
            Self::Host => SortDirection::Ascending,
            Self::Rate | Self::Total | Self::Duration => SortDirection::Descending,
        }
    }
}

/// Ordering direction for sortable table columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortDirection {
    /// Smallest / lexicographically earliest values first.
    Ascending,
    /// Largest / lexicographically latest values first.
    #[default]
    Descending,
}

impl SortDirection {
    /// Flips between [`SortDirection::Ascending`] and [`SortDirection::Descending`].
    pub const fn toggled(self) -> Self {
        match self {
            Self::Ascending => Self::Descending,
            Self::Descending => Self::Ascending,
        }
    }
}

/// Returns `true` for IP/Geo rule types that should include `,no-resolve` so prepended quick
/// rules do not trigger premature local DNS resolution for domain traffic.
#[must_use]
pub fn rule_type_needs_no_resolve(kind: &str) -> bool {
    matches!(
        kind.trim().to_ascii_uppercase().as_str(),
        "IP-CIDR" | "IP-CIDR6" | "GEOIP"
    )
}

/// Pre-computed declarative quick-rule match candidate derived from a [`ConnectionInfo`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickRuleCandidate {
    /// Mihomo rule matcher keyword (e.g. `"DOMAIN"`, `"DOMAIN-SUFFIX"`, `"PROCESS-NAME"`,
    /// `"PROCESS-PATH"`, `"IP-CIDR"`, `"IP-CIDR6"`).
    pub kind: String,
    /// Matcher payload (e.g. `"api.github.com"`, `"github.com"`, `"chrome.exe"`, `"1.1.1.1/32"`).
    pub payload: String,
}

impl QuickRuleCandidate {
    /// Formats this candidate into a complete Mihomo rule line targeting `policy`.
    ///
    /// Automatically appends `,no-resolve` for `IP-CIDR`, `IP-CIDR6`, and `GEOIP` candidates so
    /// prepended quick rules never force premature local DNS resolution.
    pub fn format_rule(&self, policy: &str) -> String {
        let policy = policy.trim();
        if rule_type_needs_no_resolve(&self.kind) {
            format!("{},{},{},no-resolve", self.kind, self.payload, policy)
        } else {
            format!("{},{},{}", self.kind, self.payload, policy)
        }
    }
}

/// Returns the current wall-clock Unix epoch timestamp in milliseconds.
pub(crate) fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Returns the preferred human-readable host label for `conn` (`sniff_host` -> `host` -> `destination_ip`).
pub(crate) fn effective_host(conn: &ConnectionInfo) -> &str {
    let sniff = conn.sniff_host.trim();
    if !sniff.is_empty() {
        return sniff;
    }
    let host = conn.host.trim();
    if !host.is_empty() {
        return host;
    }
    conn.destination_ip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("--")
}

/// Returns the elapsed connection duration in whole seconds relative to `now_unix_ms`.
pub(crate) fn connection_elapsed_secs(conn: &ConnectionInfo, now_unix_ms: u64) -> u64 {
    if conn.start_unix_ms == 0 {
        return 0;
    }
    now_unix_ms.saturating_sub(conn.start_unix_ms) / 1_000
}

pub(crate) fn rule_set_name(conn: &ConnectionInfo) -> Option<&str> {
    let kind = conn.rule.trim();
    let name = conn.rule_payload.trim();
    ((kind.eq_ignore_ascii_case("RuleSet") || kind.eq_ignore_ascii_case("RULE-SET"))
        && !name.is_empty())
    .then_some(name)
}

pub(crate) fn format_matched_rule(conn: &ConnectionInfo) -> String {
    let kind = conn.rule.trim();
    let payload = conn.rule_payload.trim();
    match (kind.is_empty(), payload.is_empty()) {
        (true, true) => "--".to_owned(),
        (false, true) => kind.to_owned(),
        (true, false) => payload.to_owned(),
        (false, false) => format!("{kind} ({payload})"),
    }
}

fn parse_ip_candidate(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim().trim_start_matches('[').trim_end_matches(']');
    trimmed.parse::<IpAddr>().ok()
}

/// Extracts a registrable/parent domain suffix from `host` (e.g. `"api.github.com"` -> `"github.com"`).
///
/// Returns `None` for empty strings, raw IP addresses, single-label hostnames, or invalid inputs.
pub fn extract_domain_suffix(host: &str) -> Option<String> {
    let cleaned = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if cleaned.is_empty()
        || cleaned.contains(char::is_whitespace)
        || cleaned.contains(',')
        || parse_ip_candidate(&cleaned).is_some()
    {
        return None;
    }

    let labels: Vec<&str> = cleaned.split('.').collect();
    if labels.len() < 2 || labels.iter().any(|l| l.is_empty()) {
        return None;
    }

    if labels.len() == 2 {
        return Some(cleaned);
    }

    let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if COMPOUND_PUBLIC_SUFFIXES.contains(&last_two.as_str()) {
        if labels.len() >= 3 {
            return Some(format!("{}.{last_two}", labels[labels.len() - 3]));
        }
        return Some(cleaned);
    }

    Some(last_two)
}

/// Pre-computes ordered declarative quick-rule candidates (`DOMAIN`, `DOMAIN-SUFFIX`,
/// `PROCESS-NAME`, `PROCESS-PATH`, and `IP-CIDR` / `IP-CIDR6`) from `conn`.
pub fn build_quick_rule_candidates(conn: &ConnectionInfo) -> Vec<QuickRuleCandidate> {
    let mut candidates = Vec::new();
    let mut push_unique = |kind: &str, payload: String| {
        let allow_comma = kind.eq_ignore_ascii_case("PROCESS-PATH");
        if payload.is_empty()
            || payload.contains(['\r', '\n'])
            || (!allow_comma && payload.contains(','))
        {
            return;
        }
        let exists = candidates.iter().any(|c: &QuickRuleCandidate| {
            c.kind.eq_ignore_ascii_case(kind) && c.payload.eq_ignore_ascii_case(&payload)
        });
        if !exists {
            candidates.push(QuickRuleCandidate {
                kind: kind.to_owned(),
                payload,
            });
        }
    };

    let primary_host = if !conn.sniff_host.trim().is_empty() {
        conn.sniff_host.trim()
    } else {
        conn.host.trim()
    };

    if !primary_host.is_empty()
        && !primary_host.contains(char::is_whitespace)
        && parse_ip_candidate(primary_host).is_none()
    {
        let normalized_host = primary_host.trim_end_matches('.').to_ascii_lowercase();
        push_unique("DOMAIN", normalized_host.clone());
        if let Some(suffix) = extract_domain_suffix(&normalized_host) {
            push_unique("DOMAIN-SUFFIX", suffix);
        }
    }

    let process = conn.process.trim();
    if !process.is_empty() {
        push_unique("PROCESS-NAME", process.to_owned());
    }

    let process_path = conn.process_path.trim();
    if !process_path.is_empty() {
        push_unique("PROCESS-PATH", process_path.to_owned());
    }

    let dest_ip = conn
        .destination_ip
        .as_deref()
        .and_then(parse_ip_candidate)
        .or_else(|| parse_ip_candidate(primary_host));
    if let Some(ip) = dest_ip {
        let (kind, cidr) = match ip {
            IpAddr::V4(v4) => ("IP-CIDR", format!("{v4}/32")),
            IpAddr::V6(v6) => ("IP-CIDR6", format!("{v6}/128")),
        };
        push_unique(kind, cidr);
    }

    candidates
}

/// Pre-computes declarative quick-rule candidates from a process [`TrafficBucket`]
/// (`PROCESS-NAME` + optional `PROCESS-PATH`).
pub fn build_quick_rule_candidates_from_process_bucket(
    bucket: &TrafficBucket,
) -> Vec<QuickRuleCandidate> {
    let mut candidates = Vec::new();
    let label = bucket.label.trim();
    if !label.is_empty() && !label.contains(['\r', '\n', ',']) {
        candidates.push(QuickRuleCandidate {
            kind: "PROCESS-NAME".to_owned(),
            payload: label.to_owned(),
        });
    }
    if let Some(path) = bucket
        .sample_process_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty() && !p.contains(['\r', '\n']))
    {
        candidates.push(QuickRuleCandidate {
            kind: "PROCESS-PATH".to_owned(),
            payload: path.to_owned(),
        });
    }
    candidates
}

/// Pre-computes declarative quick-rule candidates from a domain/host [`TrafficBucket`]
/// (`DOMAIN` + `DOMAIN-SUFFIX` for hostnames, or `IP-CIDR` / `IP-CIDR6` for IP addresses).
pub fn build_quick_rule_candidates_from_domain_bucket(
    bucket: &TrafficBucket,
) -> Vec<QuickRuleCandidate> {
    let mut candidates = Vec::new();
    let mut push_unique = |kind: &str, payload: String| {
        if payload.is_empty() || payload.contains(['\r', '\n', ',']) {
            return;
        }
        if !candidates.iter().any(|c: &QuickRuleCandidate| {
            c.kind.eq_ignore_ascii_case(kind) && c.payload.eq_ignore_ascii_case(&payload)
        }) {
            candidates.push(QuickRuleCandidate {
                kind: kind.to_owned(),
                payload,
            });
        }
    };

    let host = bucket.label.trim().trim_end_matches('.');
    if !host.is_empty() && !host.contains(char::is_whitespace) {
        if let Some(ip) = parse_ip_candidate(host) {
            let (kind, cidr) = match ip {
                IpAddr::V4(v4) => ("IP-CIDR", format!("{v4}/32")),
                IpAddr::V6(v6) => ("IP-CIDR6", format!("{v6}/128")),
            };
            push_unique(kind, cidr);
        } else {
            let normalized = host.to_ascii_lowercase();
            push_unique("DOMAIN", normalized.clone());
            if let Some(suffix) = extract_domain_suffix(&normalized) {
                push_unique("DOMAIN-SUFFIX", suffix);
            }
        }
    }

    if let Some(ip) = bucket
        .sample_dest_ip
        .as_deref()
        .and_then(parse_ip_candidate)
    {
        let (kind, cidr) = match ip {
            IpAddr::V4(v4) => ("IP-CIDR", format!("{v4}/32")),
            IpAddr::V6(v6) => ("IP-CIDR6", format!("{v6}/128")),
        };
        push_unique(kind, cidr);
    }

    candidates
}

/// Dispatches candidate generation for an aggregated [`TrafficBucket`] based on `view_mode`.
pub fn build_quick_rule_candidates_from_bucket(
    view_mode: ConnectionsViewMode,
    bucket: &TrafficBucket,
) -> Vec<QuickRuleCandidate> {
    match view_mode {
        ConnectionsViewMode::ByProcess => build_quick_rule_candidates_from_process_bucket(bucket),
        ConnectionsViewMode::ByDomain => build_quick_rule_candidates_from_domain_bucket(bucket),
        ConnectionsViewMode::Active | ConnectionsViewMode::Closed => Vec::new(),
    }
}

pub(crate) fn bucket_matches_prepared(
    bucket: &TrafficBucket,
    unknown_label: &str,
    query: &PreparedConnectionQuery<'_>,
) -> bool {
    let display_label = if bucket.label.trim().is_empty() {
        unknown_label
    } else {
        bucket.label.as_str()
    };
    query.tokens.iter().all(|(needle, needle_lower)| {
        let lower = needle_lower.as_deref();
        contains_ignore_case(display_label, needle, lower)
            || contains_ignore_case(&bucket.key, needle, lower)
            || contains_ignore_case(&bucket.primary_policy, needle, lower)
            || contains_ignore_case(&bucket.primary_rule, needle, lower)
            || bucket
                .sample_process_path
                .as_deref()
                .is_some_and(|p| contains_ignore_case(p, needle, lower))
            || bucket
                .sample_dest_ip
                .as_deref()
                .is_some_and(|ip| contains_ignore_case(ip, needle, lower))
    })
}

pub(crate) fn compare_traffic_buckets(
    a: &TrafficBucket,
    b: &TrafficBucket,
    unknown_label: &str,
    sort_column: StatsSortColumn,
    sort_direction: SortDirection,
) -> std::cmp::Ordering {
    let label_a = if a.label.trim().is_empty() {
        unknown_label
    } else {
        a.label.as_str()
    };
    let label_b = if b.label.trim().is_empty() {
        unknown_label
    } else {
        b.label.as_str()
    };
    let ord = match sort_column {
        StatsSortColumn::Name => cmp_ignore_case(label_a, label_b),
        StatsSortColumn::ActiveCount => a.active_connections.cmp(&b.active_connections),
        StatsSortColumn::Rate => a.total_bps().cmp(&b.total_bps()),
        StatsSortColumn::Total => a.total_bytes().cmp(&b.total_bytes()),
    };
    let directed = match sort_direction {
        SortDirection::Ascending => ord,
        SortDirection::Descending => ord.reverse(),
    };
    directed
        .then_with(|| b.total_bytes().cmp(&a.total_bytes()))
        .then_with(|| a.key.cmp(&b.key))
}

/// Pre-tokenized multi-term connection search query.
pub(crate) struct PreparedConnectionQuery<'a> {
    tokens: Vec<(&'a str, Option<String>)>,
}

impl<'a> PreparedConnectionQuery<'a> {
    pub(crate) fn new(query: &'a str) -> Self {
        let tokens = query
            .split_whitespace()
            .filter(|t| !t.is_empty())
            .map(prepare_search_needle)
            .collect();
        Self { tokens }
    }
}

fn port_matches_token(port: u16, needle: &str) -> bool {
    let mut buf = [0u8; 5];
    let mut n = port;
    let mut len = 0usize;
    if n == 0 {
        buf[0] = b'0';
        len = 1;
    } else {
        while n > 0 {
            buf[len] = b'0' + (n % 10) as u8;
            n /= 10;
            len += 1;
        }
        buf[..len].reverse();
    }
    let port_str = std::str::from_utf8(&buf[..len]).unwrap_or("");
    port_str.contains(needle)
}

fn connection_matches_token(
    conn: &ConnectionInfo,
    needle: &str,
    needle_lower: Option<&str>,
) -> bool {
    contains_ignore_case(&conn.host, needle, needle_lower)
        || contains_ignore_case(&conn.sniff_host, needle, needle_lower)
        || conn
            .destination_ip
            .as_deref()
            .is_some_and(|ip| contains_ignore_case(ip, needle, needle_lower))
        || conn
            .destination_port
            .is_some_and(|port| port_matches_token(port, needle))
        || contains_ignore_case(&conn.source_ip, needle, needle_lower)
        || contains_ignore_case(&conn.source_port, needle, needle_lower)
        || contains_ignore_case(&conn.process, needle, needle_lower)
        || contains_ignore_case(&conn.process_path, needle, needle_lower)
        || contains_ignore_case(&conn.conn_type, needle, needle_lower)
        || contains_ignore_case(&conn.rule, needle, needle_lower)
        || contains_ignore_case(&conn.rule_payload, needle, needle_lower)
        || conn
            .chains
            .iter()
            .any(|c| contains_ignore_case(c, needle, needle_lower))
}

pub(crate) fn connection_matches_prepared(
    conn: &ConnectionInfo,
    protocol: ProtocolFilter,
    query: &PreparedConnectionQuery<'_>,
) -> bool {
    if !protocol.matches(&conn.network) {
        return false;
    }
    query.tokens.iter().all(|(needle, needle_lower)| {
        if let Some(host) = needle.strip_prefix("host:") {
            return effective_host(conn).eq_ignore_ascii_case(host);
        }
        connection_matches_token(conn, needle, needle_lower.as_deref())
    })
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn connection_matches(
    conn: &ConnectionInfo,
    protocol: ProtocolFilter,
    needle: &str,
    _needle_lower: Option<&str>,
) -> bool {
    let prepared = PreparedConnectionQuery::new(needle);
    connection_matches_prepared(conn, protocol, &prepared)
}

pub(crate) fn compare_active_connections(
    a: &ConnectionInfo,
    b: &ConnectionInfo,
    sort_column: ConnectionSortColumn,
    sort_direction: SortDirection,
) -> std::cmp::Ordering {
    let ord = match sort_column {
        ConnectionSortColumn::Host => cmp_ignore_case(effective_host(a), effective_host(b)),
        ConnectionSortColumn::Rate => {
            let rate_a = a.download_bps.saturating_add(a.upload_bps);
            let rate_b = b.download_bps.saturating_add(b.upload_bps);
            rate_a.cmp(&rate_b)
        }
        ConnectionSortColumn::Total => {
            let total_a = a.download_bytes.saturating_add(a.upload_bytes);
            let total_b = b.download_bytes.saturating_add(b.upload_bytes);
            total_a.cmp(&total_b)
        }
        ConnectionSortColumn::Duration => {
            // Larger duration corresponds to an earlier `start_unix_ms`, making the sort order
            // strictly independent of wall-clock `now_unix_ms`.
            b.start_unix_ms.cmp(&a.start_unix_ms)
        }
    };

    let directed = match sort_direction {
        SortDirection::Ascending => ord,
        SortDirection::Descending => ord.reverse(),
    };

    directed.then_with(|| a.id.cmp(&b.id))
}

pub(crate) fn compare_closed_connections(
    a: &ClosedConnectionInfo,
    b: &ClosedConnectionInfo,
    sort_column: ConnectionSortColumn,
    sort_direction: SortDirection,
) -> std::cmp::Ordering {
    let ord = match sort_column {
        ConnectionSortColumn::Host => {
            cmp_ignore_case(effective_host(&a.info), effective_host(&b.info))
        }
        ConnectionSortColumn::Rate => {
            // Closed connections have zero instantaneous throughput; order by close timestamp so
            // descending (default) surfaces the most recently closed connections first.
            a.closed_unix_ms.cmp(&b.closed_unix_ms)
        }
        ConnectionSortColumn::Total => {
            let total_a = a.info.download_bytes.saturating_add(a.info.upload_bytes);
            let total_b = b.info.download_bytes.saturating_add(b.info.upload_bytes);
            total_a.cmp(&total_b)
        }
        ConnectionSortColumn::Duration => {
            let dur_a = a.closed_unix_ms.saturating_sub(a.info.start_unix_ms);
            let dur_b = b.closed_unix_ms.saturating_sub(b.info.start_unix_ms);
            dur_a.cmp(&dur_b)
        }
    };

    let directed = match sort_direction {
        SortDirection::Ascending => ord,
        SortDirection::Descending => ord.reverse(),
    };

    directed
        .then_with(|| b.closed_unix_ms.cmp(&a.closed_unix_ms))
        .then_with(|| a.info.id.cmp(&b.info.id))
}

/// Filters `connections` by protocol and case-insensitive whitespace-tokenized query, then sorts
/// by `(sort_column, sort_direction)` with deterministic tie-breaking by connection `id`.
pub fn filter_and_sort_connections(
    connections: &[ConnectionInfo],
    query: &str,
    protocol: ProtocolFilter,
    sort_column: ConnectionSortColumn,
    sort_direction: SortDirection,
    _now_unix_ms: u64,
) -> Vec<ConnectionInfo> {
    let prepared = PreparedConnectionQuery::new(query);

    let mut filtered: Vec<ConnectionInfo> = connections
        .iter()
        .filter(|conn| connection_matches_prepared(conn, protocol, &prepared))
        .cloned()
        .collect();

    filtered.sort_by(|a, b| compare_active_connections(a, b, sort_column, sort_direction));

    filtered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn sample_conn(
        id: &str,
        host: &str,
        sniff_host: &str,
        dest_ip: Option<&str>,
        process: &str,
        network: &str,
        down_bps: u64,
        up_bps: u64,
        down_bytes: u64,
        up_bytes: u64,
        start_unix_ms: u64,
    ) -> ConnectionInfo {
        ConnectionInfo {
            id: id.into(),
            host: host.into(),
            destination_ip: dest_ip.map(str::to_owned),
            destination_port: Some(443),
            source_ip: "127.0.0.1".into(),
            source_port: "54321".into(),
            process: process.into(),
            process_path: String::new(),
            sniff_host: sniff_host.into(),
            network: network.into(),
            conn_type: "HTTP".into(),
            rule: "DOMAIN-SUFFIX".into(),
            rule_payload: "github.com".into(),
            chains: vec!["Proxy".into(), "hk-01".into()],
            upload_bytes: up_bytes,
            download_bytes: down_bytes,
            upload_bps: up_bps,
            download_bps: down_bps,
            start_unix_ms,
        }
    }

    #[test]
    fn extract_domain_suffix_handles_standard_compound_and_ip_inputs() {
        assert_eq!(
            extract_domain_suffix("api.github.com"),
            Some("github.com".into())
        );
        assert_eq!(
            extract_domain_suffix("a.b.c.example.org."),
            Some("example.org".into())
        );
        assert_eq!(
            extract_domain_suffix("github.com"),
            Some("github.com".into())
        );
        assert_eq!(
            extract_domain_suffix("cdn.news.bbc.co.uk"),
            Some("bbc.co.uk".into())
        );
        assert_eq!(
            extract_domain_suffix("api.service.example.com.cn"),
            Some("example.com.cn".into())
        );
        assert_eq!(extract_domain_suffix("1.1.1.1"), None);
        assert_eq!(extract_domain_suffix("2606:4700:4700::1111"), None);
        assert_eq!(extract_domain_suffix("localhost"), None);
        assert_eq!(extract_domain_suffix(""), None);
    }

    #[test]
    fn build_quick_rule_candidates_prefers_sniff_host_and_handles_v4_v6_and_process() {
        let conn = sample_conn(
            "1",
            "140.82.121.4",
            "api.github.com",
            Some("140.82.121.4"),
            "chrome.exe",
            "tcp",
            100,
            50,
            1_000,
            500,
            1_000,
        );
        let candidates = build_quick_rule_candidates(&conn);
        assert_eq!(
            candidates,
            vec![
                QuickRuleCandidate {
                    kind: "DOMAIN".into(),
                    payload: "api.github.com".into(),
                },
                QuickRuleCandidate {
                    kind: "DOMAIN-SUFFIX".into(),
                    payload: "github.com".into(),
                },
                QuickRuleCandidate {
                    kind: "PROCESS-NAME".into(),
                    payload: "chrome.exe".into(),
                },
                QuickRuleCandidate {
                    kind: "IP-CIDR".into(),
                    payload: "140.82.121.4/32".into(),
                },
            ]
        );
        assert_eq!(
            candidates[1].format_rule("Proxy"),
            "DOMAIN-SUFFIX,github.com,Proxy"
        );
        assert_eq!(
            candidates[3].format_rule("Proxy"),
            "IP-CIDR,140.82.121.4/32,Proxy,no-resolve"
        );

        let mut path_conn = conn.clone();
        path_conn.process_path = r"C:\Users\Doe, John\chrome.exe".into();
        let path_candidates = build_quick_rule_candidates(&path_conn);
        assert!(path_candidates.iter().any(|c| {
            c.kind == "PROCESS-PATH" && c.payload == r"C:\Users\Doe, John\chrome.exe"
        }));

        let v6_conn = sample_conn(
            "2",
            "2606:4700:4700::1111",
            "",
            Some("2606:4700:4700::1111"),
            "",
            "udp",
            0,
            0,
            0,
            0,
            1_000,
        );
        let v6_candidates = build_quick_rule_candidates(&v6_conn);
        assert_eq!(
            v6_candidates,
            vec![QuickRuleCandidate {
                kind: "IP-CIDR6".into(),
                payload: "2606:4700:4700::1111/128".into(),
            }]
        );
        assert_eq!(
            v6_candidates[0].format_rule("DIRECT"),
            "IP-CIDR6,2606:4700:4700::1111/128,DIRECT,no-resolve"
        );
    }

    #[gpui::test]
    fn scoped_disconnect_freezes_protocol_search_and_paused_generation(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::ConnectionsTabState;
        use std::sync::Arc;
        let mut state = cx.update(ConnectionsTabState::new);
        let mut activity = verve_core::ActivitySlice {
            connection_generation: 5,
            connections: Arc::new(vec![
                sample_conn("a", "a.test", "", None, "", "tcp", 0, 0, 0, 0, 11),
                sample_conn("b", "a.test", "", None, "", "udp", 0, 0, 0, 0, 12),
                sample_conn("c", "c.test", "", None, "", "tcp", 0, 0, 0, 0, 13),
            ]),
            ..Default::default()
        };
        assert!(state.selection(&activity).is_none());
        state.search_query = "host:A.TEST".into();
        let mut similar = activity.clone();
        let rows = Arc::make_mut(&mut similar.connections);
        rows[0].sniff_host = "sub.a.test".into();
        rows[2].process = "a.test".into();
        assert_eq!(
            state.selection(&similar).unwrap().targets,
            [("b".into(), 12)].into()
        );
        state.search_query = "a.test".into();
        assert_eq!(state.selection(&activity).unwrap().targets.len(), 2);
        state.set_protocol_filter(ProtocolFilter::Tcp);
        let frozen = state.selection(&activity).unwrap();
        state.toggle_pause(
            activity.connections.clone(),
            activity.connection_stats.clone(),
            activity.connection_generation,
        );
        state.search_query.clear();
        state.set_protocol_filter(ProtocolFilter::All);
        activity.connection_generation = 6;
        activity.connections = Arc::new(vec![]);
        let paused = state.selection(&activity).unwrap();
        assert_eq!(paused.generation, 5);
        assert_eq!(paused.targets.len(), 3);
        assert_eq!(frozen.targets, [("a".into(), 11)].into());
    }

    #[test]
    fn rule_source_requires_explicit_rule_set() {
        let mut c = sample_conn("1", "a.test", "", None, "", "tcp", 0, 0, 0, 0, 1);
        c.rule_payload = "example".into();
        for kind in ["RuleSet", "RULE-SET"] {
            c.rule = kind.into();
            assert_eq!(super::rule_set_name(&c), Some("example"));
        }
        c.rule_payload.clear();
        assert_eq!(super::rule_set_name(&c), None);
        c.rule = "DomainSuffix".into();
        c.rule_payload = "example".into();
        assert_eq!(super::rule_set_name(&c), None);
    }

    #[test]
    fn filter_and_sort_connections_supports_protocol_keyword_and_all_columns() {
        let now = 100_000;
        let list = vec![
            sample_conn(
                "c1",
                "zeta.example.com",
                "",
                Some("1.1.1.1"),
                "curl",
                "tcp",
                500,
                100,
                10_000,
                2_000,
                90_000,
            ),
            sample_conn(
                "c2",
                "alpha.github.com",
                "",
                Some("8.8.8.8"),
                "firefox.exe",
                "udp",
                2_000,
                1_000,
                4_000,
                1_000,
                50_000,
            ),
            sample_conn(
                "c3",
                "beta.rust-lang.org",
                "crates.io",
                Some("9.9.9.9"),
                "cargo",
                "tcp",
                100,
                50,
                80_000,
                5_000,
                80_000,
            ),
        ];

        let udp_only = filter_and_sort_connections(
            &list,
            "",
            ProtocolFilter::Udp,
            ConnectionSortColumn::Rate,
            SortDirection::Descending,
            now,
        );
        assert_eq!(udp_only.len(), 1);
        assert_eq!(udp_only[0].id, "c2");

        let by_sniff = filter_and_sort_connections(
            &list,
            "CRATES.IO",
            ProtocolFilter::All,
            ConnectionSortColumn::Host,
            SortDirection::Ascending,
            now,
        );
        assert_eq!(by_sniff.len(), 1);
        assert_eq!(by_sniff[0].id, "c3");

        let by_proc = filter_and_sort_connections(
            &list,
            "firefox",
            ProtocolFilter::All,
            ConnectionSortColumn::Host,
            SortDirection::Ascending,
            now,
        );
        assert_eq!(by_proc.len(), 1);
        assert_eq!(by_proc[0].id, "c2");

        let by_host = filter_and_sort_connections(
            &list,
            "",
            ProtocolFilter::All,
            ConnectionSortColumn::Host,
            SortDirection::Ascending,
            now,
        );
        assert_eq!(
            by_host.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["c2", "c3", "c1"]
        );

        let by_rate = filter_and_sort_connections(
            &list,
            "",
            ProtocolFilter::All,
            ConnectionSortColumn::Rate,
            SortDirection::Descending,
            now,
        );
        assert_eq!(
            by_rate.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["c2", "c1", "c3"]
        );

        let by_total = filter_and_sort_connections(
            &list,
            "",
            ProtocolFilter::All,
            ConnectionSortColumn::Total,
            SortDirection::Descending,
            now,
        );
        assert_eq!(
            by_total.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["c3", "c1", "c2"]
        );

        let by_dur = filter_and_sort_connections(
            &list,
            "",
            ProtocolFilter::All,
            ConnectionSortColumn::Duration,
            SortDirection::Descending,
            now,
        );
        assert_eq!(
            by_dur.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["c2", "c3", "c1"]
        );
    }

    #[test]
    fn connection_matches_extended_fields_and_multi_term_queries() {
        let mut conn = sample_conn(
            "c-ext",
            "api.github.com",
            "",
            Some("140.82.121.4"),
            "code.exe",
            "tcp",
            100,
            50,
            1_000,
            500,
            1_000,
        );
        conn.process_path = r"C:\Program Files\VSCode\code.exe".into();
        conn.source_ip = "192.168.1.50".into();
        conn.source_port = "61234".into();
        conn.destination_port = Some(8443);
        conn.conn_type = "SOCKS5".into();

        assert!(connection_matches(
            &conn,
            ProtocolFilter::All,
            "vscode",
            None
        ));
        assert!(connection_matches(
            &conn,
            ProtocolFilter::All,
            "192.168.1.50",
            None
        ));
        assert!(connection_matches(
            &conn,
            ProtocolFilter::All,
            "61234",
            None
        ));
        assert!(connection_matches(&conn, ProtocolFilter::All, "8443", None));
        assert!(connection_matches(
            &conn,
            ProtocolFilter::All,
            "socks5",
            None
        ));
        // Multi-term whitespace-tokenized query (all tokens must match).
        assert!(connection_matches(
            &conn,
            ProtocolFilter::Tcp,
            "vscode 8443 socks5",
            None
        ));
        assert!(!connection_matches(
            &conn,
            ProtocolFilter::Tcp,
            "vscode 9999",
            None
        ));
    }

    #[test]
    fn traffic_bucket_candidates_and_sorting_cover_process_domain_and_ip() {
        let proc_bucket = TrafficBucket {
            key: "chrome.exe".into(),
            label: "Chrome.exe".into(),
            active_connections: 3,
            total_connections: 8,
            upload_bps: 100,
            download_bps: 900,
            upload_bytes: 1_000,
            download_bytes: 9_000,
            primary_policy: "Proxy".into(),
            primary_rule: "DOMAIN-SUFFIX (github.com)".into(),
            sample_process_path: Some(r"C:\Program Files\Chrome.exe".into()),
            sample_dest_ip: None,
            last_seen_unix_ms: 2_000,
        };
        let proc_cands =
            build_quick_rule_candidates_from_bucket(ConnectionsViewMode::ByProcess, &proc_bucket);
        assert_eq!(proc_cands.len(), 2);
        assert_eq!(proc_cands[0].kind, "PROCESS-NAME");
        assert_eq!(proc_cands[0].payload, "Chrome.exe");
        assert_eq!(proc_cands[1].kind, "PROCESS-PATH");

        let domain_bucket = TrafficBucket {
            key: "api.github.com".into(),
            label: "api.github.com".into(),
            active_connections: 1,
            total_connections: 2,
            upload_bps: 20,
            download_bps: 80,
            upload_bytes: 500,
            download_bytes: 1_500,
            primary_policy: "Proxy".into(),
            primary_rule: "DOMAIN-SUFFIX (github.com)".into(),
            sample_process_path: None,
            sample_dest_ip: Some("140.82.114.6".into()),
            last_seen_unix_ms: 2_000,
        };
        let dom_cands =
            build_quick_rule_candidates_from_bucket(ConnectionsViewMode::ByDomain, &domain_bucket);
        assert_eq!(dom_cands[0].kind, "DOMAIN");
        assert_eq!(dom_cands[0].payload, "api.github.com");
        assert_eq!(dom_cands[1].kind, "DOMAIN-SUFFIX");
        assert_eq!(dom_cands[1].payload, "github.com");
        assert_eq!(dom_cands[2].kind, "IP-CIDR");
        assert_eq!(dom_cands[2].payload, "140.82.114.6/32");

        let ip_bucket = TrafficBucket {
            key: "2606:4700:4700::1111".into(),
            label: "2606:4700:4700::1111".into(),
            ..Default::default()
        };
        let ip_cands =
            build_quick_rule_candidates_from_bucket(ConnectionsViewMode::ByDomain, &ip_bucket);
        assert_eq!(ip_cands.len(), 1);
        assert_eq!(ip_cands[0].kind, "IP-CIDR6");
        assert_eq!(ip_cands[0].payload, "2606:4700:4700::1111/128");

        let prepared = PreparedConnectionQuery::new("chrome proxy");
        assert!(bucket_matches_prepared(&proc_bucket, "Unknown", &prepared));
        assert!(!bucket_matches_prepared(
            &domain_bucket,
            "Unknown",
            &prepared
        ));
    }
}
