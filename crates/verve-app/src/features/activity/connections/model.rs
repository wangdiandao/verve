//! Pure data models, filtering, sorting, and quick-rule candidate generation for Connections.

use std::net::IpAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use verve_core::ClosedConnectionInfo;
use verve_core::kernel::ConnectionInfo;

use super::super::{cmp_ignore_case, contains_ignore_case, prepare_search_needle};

/// Common two-label public suffixes used to avoid collapsing domains like `api.example.co.uk`
/// into `co.uk`.
const COMPOUND_PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk", "org.uk", "ac.uk", "gov.uk", "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn",
    "com.hk", "com.tw", "org.tw", "com.au", "net.au", "org.au", "co.jp", "ne.jp", "or.jp",
    "com.sg", "co.kr", "com.br", "co.in",
];

/// Sub-mode toggled inside the Connections tab (`Active` live stream vs `Closed` history).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionsViewMode {
    /// Live active connections reported by Mihomo.
    #[default]
    Active,
    /// Bounded ring buffer of recently closed connections (up to 200 entries).
    Closed,
}

impl ConnectionsViewMode {
    /// Returns the stable string identifier for UI selection controls.
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Closed => "closed",
        }
    }

    /// Parses a [`ConnectionsViewMode`] from its stable string identifier.
    pub fn from_id_str(id: &str) -> Self {
        match id {
            "closed" => Self::Closed,
            _ => Self::Active,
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

/// Pre-computed declarative quick-rule match candidate derived from a [`ConnectionInfo`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickRuleCandidate {
    /// Mihomo rule matcher keyword (e.g. `"DOMAIN"`, `"DOMAIN-SUFFIX"`, `"PROCESS-NAME"`, `"IP-CIDR"`).
    pub kind: String,
    /// Matcher payload (e.g. `"api.github.com"`, `"github.com"`, `"chrome.exe"`, `"1.1.1.1/32"`).
    pub payload: String,
}

impl QuickRuleCandidate {
    /// Formats this candidate into a complete Mihomo rule line targeting `policy`.
    pub fn format_rule(&self, policy: &str) -> String {
        format!("{},{},{}", self.kind, self.payload, policy.trim())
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
/// `PROCESS-NAME`, and `IP-CIDR`) from `conn`.
pub fn build_quick_rule_candidates(conn: &ConnectionInfo) -> Vec<QuickRuleCandidate> {
    let mut candidates = Vec::new();
    let mut push_unique = |kind: &str, payload: String| {
        if payload.is_empty() || payload.contains(',') || payload.contains(['\r', '\n']) {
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

    let dest_ip = conn
        .destination_ip
        .as_deref()
        .and_then(parse_ip_candidate)
        .or_else(|| parse_ip_candidate(primary_host));
    if let Some(ip) = dest_ip {
        let cidr = match ip {
            IpAddr::V4(v4) => format!("{v4}/32"),
            IpAddr::V6(v6) => format!("{v6}/128"),
        };
        push_unique("IP-CIDR", cidr);
    }

    candidates
}

pub(crate) fn connection_matches(
    conn: &ConnectionInfo,
    protocol: ProtocolFilter,
    needle: &str,
    needle_lower: Option<&str>,
) -> bool {
    if !protocol.matches(&conn.network) {
        return false;
    }
    if needle.is_empty() {
        return true;
    }
    contains_ignore_case(&conn.host, needle, needle_lower)
        || contains_ignore_case(&conn.sniff_host, needle, needle_lower)
        || conn
            .destination_ip
            .as_deref()
            .is_some_and(|ip| contains_ignore_case(ip, needle, needle_lower))
        || contains_ignore_case(&conn.process, needle, needle_lower)
        || contains_ignore_case(&conn.rule, needle, needle_lower)
        || contains_ignore_case(&conn.rule_payload, needle, needle_lower)
        || conn
            .chains
            .iter()
            .any(|c| contains_ignore_case(c, needle, needle_lower))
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

/// Filters `connections` by protocol and case-insensitive substring query, then sorts by
/// `(sort_column, sort_direction)` with deterministic tie-breaking by connection `id`.
pub fn filter_and_sort_connections(
    connections: &[ConnectionInfo],
    query: &str,
    protocol: ProtocolFilter,
    sort_column: ConnectionSortColumn,
    sort_direction: SortDirection,
    _now_unix_ms: u64,
) -> Vec<ConnectionInfo> {
    let (needle, needle_lower) = prepare_search_needle(query);
    let needle_lower = needle_lower.as_deref();

    let mut filtered: Vec<ConnectionInfo> = connections
        .iter()
        .filter(|conn| connection_matches(conn, protocol, needle, needle_lower))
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
        assert_eq!(
            build_quick_rule_candidates(&v6_conn),
            vec![QuickRuleCandidate {
                kind: "IP-CIDR".into(),
                payload: "2606:4700:4700::1111/128".into(),
            }]
        );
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
}
