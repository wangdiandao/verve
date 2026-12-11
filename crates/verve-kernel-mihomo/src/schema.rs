//! Private Mihomo REST / WebSocket wire schemas and conversions into `verve-kernel` domain types.

use std::collections::{BTreeMap, HashMap};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize};
use verve_kernel::{
    ConnectionInfo, DnsAnswer, DnsQueryResult, KernelError, LogEntry, LogLevel, MemorySample,
    ProxyGroup, ProxyGroupKind, ProxyMode, ProxyNode, ProxyProviderInfo, ProxyTopology, RuleEntry,
    RuleProviderInfo, RuleSnapshot, TelemetryEvent, TelemetryKind, TrafficSample,
};

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub(crate) struct VersionResponse {
    pub(crate) version: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ErrorMessageResponse {
    #[serde(default)]
    pub(crate) message: Option<String>,
}

/// Subset of Mihomo `GET /configs` used to confirm live runtime state.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct ConfigsResponse {
    #[serde(default)]
    pub(crate) tun: Option<TunConfigsResponse>,
}

/// Live TUN listener state from `GET /configs` (`tun.enable` is reset to `false` by Mihomo when
/// creating the TUN device fails).
#[derive(Debug, Default, Deserialize)]
pub(crate) struct TunConfigsResponse {
    #[serde(default)]
    pub(crate) enable: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct ReloadConfigRequest<'a> {
    pub(crate) path: &'a str,
}

#[derive(Debug, Serialize)]
pub(crate) struct PatchModeRequest {
    pub(crate) mode: ProxyMode,
}

#[derive(Debug, Serialize)]
pub(crate) struct SelectProxyRequest<'a> {
    pub(crate) name: &'a str,
}

#[derive(Debug, Deserialize)]
pub(crate) struct DelayResponse {
    pub(crate) delay: u64,
}

#[derive(Debug, Deserialize)]
pub(crate) struct DnsQueryResponse {
    #[serde(rename = "Status", alias = "status", default)]
    status: u32,
    #[serde(rename = "Answer", alias = "answer", default)]
    answer: Option<Vec<RawDnsAnswer>>,
    #[serde(rename = "Comment", alias = "comment", default)]
    comment: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawDnsAnswer {
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    record_type: u16,
    #[serde(rename = "TTL", alias = "ttl", default)]
    ttl: u32,
    #[serde(default)]
    data: String,
}

impl DnsQueryResponse {
    pub(crate) fn into_dns_query_result(self) -> DnsQueryResult {
        let answers = self
            .answer
            .unwrap_or_default()
            .into_iter()
            .map(|entry| DnsAnswer {
                name: entry.name,
                record_type: entry.record_type,
                ttl: entry.ttl,
                data: entry.data,
            })
            .collect();
        let comment = self
            .comment
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        DnsQueryResult {
            status: self.status,
            answers,
            comment,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct ProxiesResponse {
    #[serde(default)]
    proxies: BTreeMap<String, RawProxyEntry>,
}

#[derive(Debug, Deserialize)]
struct RawProxyEntry {
    #[serde(default)]
    name: Option<String>,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    udp: bool,
    #[serde(default = "default_true")]
    alive: bool,
    #[serde(default)]
    now: Option<String>,
    #[serde(default)]
    fixed: Option<String>,
    #[serde(default)]
    all: Option<Vec<String>>,
    #[serde(default)]
    hidden: bool,
    #[serde(rename = "testUrl", default)]
    test_url: Option<String>,
    #[serde(default)]
    history: Vec<RawDelayHistory>,
}

#[derive(Debug, Deserialize)]
struct RawDelayHistory {
    #[serde(default)]
    delay: u64,
}

impl ProxiesResponse {
    pub(crate) fn into_topology(self) -> ProxyTopology {
        let mut groups = Vec::new();
        let mut nodes = BTreeMap::new();

        for (key, raw) in self.proxies {
            let name = raw
                .name
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| key.clone());

            if let Some(all) = raw.all {
                groups.push(ProxyGroup {
                    name,
                    kind: map_group_kind(&raw.kind),
                    now: raw.now.filter(|s| !s.is_empty()),
                    fixed: raw.fixed.filter(|s| !s.is_empty()),
                    all,
                    hidden: raw.hidden,
                    test_url: normalize_group_test_url(raw.test_url),
                });
            } else {
                let latest_delay_ms = raw
                    .history
                    .iter()
                    .rev()
                    .find(|entry| entry.delay > 0)
                    .map(|entry| u16::try_from(entry.delay).unwrap_or(u16::MAX));

                nodes.insert(
                    name.clone(),
                    ProxyNode {
                        name,
                        protocol: raw.kind,
                        udp: raw.udp,
                        latest_delay_ms,
                        alive: raw.alive,
                    },
                );
            }
        }

        // Mihomo's `GET /proxies` returns an unordered map, while `GLOBAL.all` preserves the
        // profile's `proxy-groups` declaration order (matching Clash Verge Rev's group ordering).
        let global_order: HashMap<String, usize> = groups
            .iter()
            .find(|g| g.name == "GLOBAL")
            .map(|global| {
                let mut order = HashMap::with_capacity(global.all.len());
                for (idx, member) in global.all.iter().enumerate() {
                    order.entry(member.clone()).or_insert(idx);
                }
                order
            })
            .unwrap_or_default();

        groups.sort_by(|a, b| {
            group_sort_key(&a.name, &global_order).cmp(&group_sort_key(&b.name, &global_order))
        });

        ProxyTopology { groups, nodes }
    }
}

/// Test URL Mihomo assigns to groups without a `url` option (`C.DefaultTestURL`).
const MIHOMO_DEFAULT_TEST_URL: &str = "https://www.gstatic.com/generate_204";

/// Keeps a group's `testUrl` only when the profile set one. Mihomo reports its built-in default
/// for automatic groups without a `url` (and omits it for selectors), so the default counts as
/// unset and the group falls back to Verve's configured test URL.
fn normalize_group_test_url(raw: Option<String>) -> Option<String> {
    raw.map(|url| url.trim().to_owned())
        .filter(|url| !url.is_empty() && url != MIHOMO_DEFAULT_TEST_URL)
}

fn group_sort_key<'a>(
    name: &'a str,
    global_order: &HashMap<String, usize>,
) -> (u8, usize, &'a str) {
    if name == "GLOBAL" {
        (2, usize::MAX, name)
    } else if let Some(&idx) = global_order.get(name) {
        (0, idx, name)
    } else {
        (1, usize::MAX, name)
    }
}

fn map_group_kind(raw: &str) -> ProxyGroupKind {
    match raw.to_ascii_lowercase().as_str() {
        "selector" | "select" => ProxyGroupKind::Select,
        "urltest" | "url-test" => ProxyGroupKind::UrlTest,
        "fallback" => ProxyGroupKind::Fallback,
        "loadbalance" | "load-balance" => ProxyGroupKind::LoadBalance,
        "relay" => ProxyGroupKind::Relay,
        "direct" => ProxyGroupKind::Direct,
        "reject" => ProxyGroupKind::Reject,
        _ => ProxyGroupKind::Unknown(raw.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct ProxyProvidersResponse {
    #[serde(default)]
    providers: BTreeMap<String, RawProxyProvider>,
}

#[derive(Debug, Deserialize)]
struct RawProxyProvider {
    #[serde(default)]
    name: Option<String>,
    #[serde(rename = "vehicleType", default)]
    vehicle_type: String,
    #[serde(default)]
    proxies: Vec<RawProviderProxy>,
    #[serde(rename = "updatedAt", default)]
    updated_at: Option<String>,
    #[serde(rename = "subscriptionInfo", default)]
    subscription_info: Option<RawProviderSubscriptionInfo>,
}

#[derive(Debug, Deserialize)]
struct RawProviderProxy {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct RawProviderSubscriptionInfo {
    #[serde(rename = "Upload", alias = "upload", default)]
    upload: Option<u64>,
    #[serde(rename = "Download", alias = "download", default)]
    download: Option<u64>,
    #[serde(rename = "Total", alias = "total", default)]
    total: Option<u64>,
    #[serde(rename = "Expire", alias = "expire", default)]
    expire: Option<i64>,
}

impl ProxyProvidersResponse {
    pub(crate) fn into_providers(self) -> Vec<ProxyProviderInfo> {
        let mut providers: Vec<ProxyProviderInfo> = self
            .providers
            .into_iter()
            .filter(|(_, raw)| !raw.vehicle_type.eq_ignore_ascii_case("Compatible"))
            .map(|(key, raw)| {
                let name = raw.name.filter(|s| !s.is_empty()).unwrap_or(key);
                let proxies = raw
                    .proxies
                    .into_iter()
                    .map(|p| p.name)
                    .filter(|n| !n.is_empty())
                    .collect();
                let (
                    subscription_upload,
                    subscription_download,
                    subscription_total,
                    subscription_expire,
                ) = match raw.subscription_info {
                    Some(info) => (
                        info.upload,
                        info.download,
                        info.total.filter(|&v| v > 0),
                        info.expire.filter(|&v| v > 0),
                    ),
                    None => (None, None, None, None),
                };

                ProxyProviderInfo {
                    name,
                    vehicle_type: raw.vehicle_type,
                    proxies,
                    updated_at: raw.updated_at.filter(|s| !s.is_empty()),
                    subscription_upload,
                    subscription_download,
                    subscription_total,
                    subscription_expire,
                }
            })
            .collect();

        providers.sort_by(|a, b| a.name.cmp(&b.name));
        providers
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct RulesResponse {
    #[serde(default)]
    rules: Vec<RawRuleEntry>,
}

#[derive(Debug, Deserialize)]
struct RawRuleEntry {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    payload: String,
    #[serde(default)]
    proxy: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RuleProvidersResponse {
    #[serde(default)]
    providers: BTreeMap<String, RawRuleProvider>,
}

#[derive(Debug, Deserialize)]
struct RawRuleProvider {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    behavior: String,
    #[serde(rename = "vehicleType", default)]
    vehicle_type: String,
    #[serde(rename = "ruleCount", default)]
    rule_count: usize,
    #[serde(rename = "updatedAt", default)]
    updated_at: Option<String>,
}

pub(crate) fn into_rule_snapshot(
    rules_resp: RulesResponse,
    providers_resp: Option<RuleProvidersResponse>,
) -> RuleSnapshot {
    let rules = rules_resp
        .rules
        .into_iter()
        .map(|entry| RuleEntry {
            kind: entry.kind,
            payload: entry.payload,
            proxy: entry.proxy,
        })
        .collect();

    let providers = providers_resp
        .map(|resp| {
            resp.providers
                .into_iter()
                .map(|(key, provider)| RuleProviderInfo {
                    name: provider.name.filter(|s| !s.is_empty()).unwrap_or(key),
                    behavior: provider.behavior,
                    vehicle_type: provider.vehicle_type,
                    rule_count: provider.rule_count,
                    updated_at: provider.updated_at.filter(|s| !s.is_empty()),
                })
                .collect()
        })
        .unwrap_or_default();

    RuleSnapshot { rules, providers }
}

#[derive(Debug, Deserialize)]
struct TrafficFrame {
    #[serde(default)]
    up: u64,
    #[serde(default)]
    down: u64,
}

#[derive(Debug, Deserialize)]
struct MemoryFrame {
    #[serde(default)]
    inuse: u64,
}

#[derive(Debug, Deserialize)]
struct ConnectionsFrame {
    #[serde(rename = "uploadTotal", default)]
    upload_total: u64,
    #[serde(rename = "downloadTotal", default)]
    download_total: u64,
    #[serde(default)]
    connections: Option<Vec<RawConnection>>,
}

#[derive(Debug, Deserialize)]
struct RawConnection {
    #[serde(default)]
    id: String,
    #[serde(default)]
    metadata: RawConnectionMetadata,
    #[serde(default)]
    upload: u64,
    #[serde(default)]
    download: u64,
    #[serde(default)]
    start: String,
    #[serde(default)]
    chains: Vec<String>,
    #[serde(default)]
    rule: String,
    #[serde(rename = "rulePayload", default)]
    rule_payload: String,
}

#[derive(Debug, Default, Deserialize)]
struct RawConnectionMetadata {
    #[serde(default)]
    host: String,
    #[serde(rename = "destinationIP", default)]
    destination_ip: Option<String>,
    #[serde(
        rename = "destinationPort",
        default,
        deserialize_with = "deserialize_opt_port"
    )]
    destination_port: Option<u16>,
    #[serde(rename = "sourceIP", default)]
    source_ip: String,
    #[serde(
        rename = "sourcePort",
        default,
        deserialize_with = "deserialize_port_string"
    )]
    source_port: String,
    #[serde(default)]
    process: String,
    #[serde(rename = "processPath", default)]
    process_path: String,
    #[serde(rename = "sniffHost", default)]
    sniff_host: String,
    #[serde(rename = "remoteDestination", default)]
    remote_destination: Option<String>,
    #[serde(default)]
    network: String,
    #[serde(rename = "type", default)]
    conn_type: String,
}

#[derive(Debug, Deserialize)]
struct LogFrame {
    #[serde(rename = "type", default)]
    level: String,
    #[serde(default)]
    payload: String,
    #[serde(default)]
    time: Option<String>,
}

pub(crate) fn parse_telemetry_frame(
    kind: TelemetryKind,
    payload: &str,
) -> Result<TelemetryEvent, KernelError> {
    match kind {
        TelemetryKind::Traffic => {
            let frame: TrafficFrame = serde_json::from_str(payload).map_err(|err| {
                KernelError::Protocol(format!("invalid Mihomo traffic frame: {err}"))
            })?;
            Ok(TelemetryEvent::Traffic(TrafficSample {
                up_bps: frame.up,
                down_bps: frame.down,
            }))
        }
        TelemetryKind::Memory => {
            let frame: MemoryFrame = serde_json::from_str(payload).map_err(|err| {
                KernelError::Protocol(format!("invalid Mihomo memory frame: {err}"))
            })?;
            Ok(TelemetryEvent::Memory(MemorySample {
                inuse_bytes: frame.inuse,
            }))
        }
        TelemetryKind::Connections => {
            let frame: ConnectionsFrame = serde_json::from_str(payload).map_err(|err| {
                KernelError::Protocol(format!("invalid Mihomo connections frame: {err}"))
            })?;
            let connections = frame
                .connections
                .unwrap_or_default()
                .into_iter()
                .map(|conn| {
                    let destination_ip = conn.metadata.destination_ip.filter(|s| !s.is_empty());
                    let remote_dest = conn.metadata.remote_destination.filter(|s| !s.is_empty());
                    let host = if !conn.metadata.host.is_empty() {
                        conn.metadata.host
                    } else {
                        destination_ip.clone().or(remote_dest).unwrap_or_default()
                    };
                    let start_unix_ms = parse_rfc3339_to_unix_ms(&conn.start).unwrap_or(0);

                    ConnectionInfo {
                        id: conn.id,
                        host,
                        destination_ip,
                        destination_port: conn.metadata.destination_port,
                        source_ip: conn.metadata.source_ip,
                        source_port: conn.metadata.source_port,
                        process: conn.metadata.process,
                        process_path: conn.metadata.process_path,
                        sniff_host: conn.metadata.sniff_host,
                        network: conn.metadata.network,
                        conn_type: conn.metadata.conn_type,
                        rule: conn.rule,
                        rule_payload: conn.rule_payload,
                        chains: conn.chains,
                        upload_bytes: conn.upload,
                        download_bytes: conn.download,
                        upload_bps: 0,
                        download_bps: 0,
                        start_unix_ms,
                    }
                })
                .collect();

            Ok(TelemetryEvent::Connections {
                upload_total: frame.upload_total,
                download_total: frame.download_total,
                connections,
            })
        }
        TelemetryKind::Logs => {
            let frame: LogFrame = serde_json::from_str(payload)
                .map_err(|err| KernelError::Protocol(format!("invalid Mihomo log frame: {err}")))?;
            let timestamp_unix_ms = frame
                .time
                .as_deref()
                .and_then(parse_rfc3339_to_unix_ms)
                .unwrap_or_else(now_unix_ms);

            Ok(TelemetryEvent::Log(LogEntry {
                level: map_log_level(&frame.level),
                payload: frame.payload,
                timestamp_unix_ms,
            }))
        }
    }
}

fn map_log_level(raw: &str) -> LogLevel {
    match raw.to_ascii_lowercase().as_str() {
        "debug" => LogLevel::Debug,
        "info" => LogLevel::Info,
        "warn" | "warning" => LogLevel::Warning,
        "error" | "err" | "fatal" | "panic" => LogLevel::Error,
        _ => LogLevel::Info,
    }
}

fn now_unix_ms() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    u64::try_from(millis).unwrap_or(u64::MAX)
}

fn deserialize_port_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum PortValue {
        Num(u16),
        Str(String),
    }

    let opt = Option::<PortValue>::deserialize(deserializer)?;
    match opt {
        None => Ok(String::new()),
        Some(PortValue::Num(port)) => Ok(if port > 0 {
            port.to_string()
        } else {
            String::new()
        }),
        Some(PortValue::Str(s)) => Ok(s.trim().to_owned()),
    }
}

fn deserialize_opt_port<'de, D>(deserializer: D) -> Result<Option<u16>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum PortValue {
        Num(u16),
        Str(String),
    }

    let opt = Option::<PortValue>::deserialize(deserializer)?;
    match opt {
        None => Ok(None),
        Some(PortValue::Num(port)) => Ok((port > 0).then_some(port)),
        Some(PortValue::Str(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            match trimmed.parse::<u16>() {
                Ok(port) if port > 0 => Ok(Some(port)),
                Ok(_) => Ok(None),
                Err(_) => Ok(None),
            }
        }
    }
}

/// Parses an RFC 3339 timestamp string into Unix epoch milliseconds.
fn parse_rfc3339_to_unix_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if !s.is_ascii() || s.len() < 20 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !matches!(bytes.get(10), Some(b'T' | b't' | b' '))
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }

    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: i64 = s[11..13].parse().ok()?;
    let minute: i64 = s[14..16].parse().ok()?;
    let second: i64 = s[17..19].parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }

    let mut idx = 19;
    let mut millis: i64 = 0;
    if bytes.get(idx) == Some(&b'.') {
        idx += 1;
        let frac_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        let frac = &s[frac_start..idx];
        let mut factor = 100;
        for ch in frac.bytes().take(3) {
            millis += i64::from(ch - b'0') * factor;
            factor /= 10;
        }
    }

    let tz_str = &s[idx..];
    let offset_secs: i64 = if tz_str.eq_ignore_ascii_case("z") {
        0
    } else if tz_str.len() == 6
        && (tz_str.starts_with('+') || tz_str.starts_with('-'))
        && tz_str.as_bytes()[3] == b':'
    {
        let sign = if tz_str.starts_with('+') { 1 } else { -1 };
        let off_h: i64 = tz_str[1..3].parse().ok()?;
        let off_m: i64 = tz_str[4..6].parse().ok()?;
        sign * (off_h * 3600 + off_m * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second - offset_secs;
    let total_ms = secs.checked_mul(1_000)?.checked_add(millis)?;
    u64::try_from(total_ms).ok()
}

/// Howard Hinnant's civil-from-days algorithm returning days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configs_response_reports_live_tun_state() {
        let up: ConfigsResponse = serde_json::from_str(
            r#"{"port":0,"mixed-port":7897,"tun":{"enable":true,"device":"Mihomo","stack":"mixed"}}"#,
        )
        .unwrap();
        assert!(up.tun.is_some_and(|tun| tun.enable));

        // Mihomo resets `tun.enable` to false when creating the device fails.
        let failed: ConfigsResponse =
            serde_json::from_str(r#"{"mixed-port":7897,"tun":{"enable":false}}"#).unwrap();
        assert!(!failed.tun.is_some_and(|tun| tun.enable));

        let absent: ConfigsResponse = serde_json::from_str(r#"{"mixed-port":7897}"#).unwrap();
        assert!(absent.tun.is_none());
    }

    #[test]
    fn maps_proxies_groups_nodes_and_sorts_deterministically() {
        let json = r#"{
            "proxies": {
                "GLOBAL": {
                    "name": "GLOBAL",
                    "type": "Selector",
                    "now": "Proxy",
                    "all": ["Proxy", "DIRECT"],
                    "hidden": false
                },
                "Auto": {
                    "name": "Auto",
                    "type": "URLTest",
                    "now": "香港 01",
                    "fixed": "香港 01",
                    "all": ["香港 01", "tokyo-01"],
                    "hidden": true
                },
                "Proxy": {
                    "name": "Proxy",
                    "type": "Select",
                    "now": "香港 01",
                    "fixed": "",
                    "all": ["Auto", "香港 01", "DIRECT"]
                },
                "香港 01": {
                    "name": "香港 01",
                    "type": "VLESS",
                    "udp": true,
                    "history": [
                        {"delay": 88},
                        {"delay": 0}
                    ]
                },
                "tokyo-01": {
                    "name": "tokyo-01",
                    "type": "Trojan",
                    "udp": false,
                    "alive": false,
                    "history": [
                        {"delay": 55},
                        {"delay": 42}
                    ]
                }
            }
        }"#;

        let resp: ProxiesResponse = serde_json::from_str(json).expect("valid proxies JSON");
        let topology = resp.into_topology();

        let group_names: Vec<&str> = topology.groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(group_names, vec!["Proxy", "Auto", "GLOBAL"]);
        assert_eq!(topology.groups[0].kind, ProxyGroupKind::Select);
        assert_eq!(topology.groups[0].fixed, None);
        assert_eq!(topology.groups[1].kind, ProxyGroupKind::UrlTest);
        assert_eq!(topology.groups[1].fixed.as_deref(), Some("香港 01"));
        assert!(topology.groups[1].hidden);

        let hk = &topology.nodes["香港 01"];
        assert_eq!(hk.protocol, "VLESS");
        assert!(hk.udp);
        assert!(hk.alive);
        assert_eq!(hk.latest_delay_ms, Some(88));

        let tokyo = &topology.nodes["tokyo-01"];
        assert!(!tokyo.alive);
        assert_eq!(tokyo.latest_delay_ms, Some(42));
    }

    #[test]
    fn keeps_group_test_url_only_when_profile_sets_one() {
        let json = r#"{
            "proxies": {
                "Custom": {"type": "URLTest", "all": ["a"], "testUrl": " https://cp.cloudflare.com/ "},
                "Defaulted": {"type": "Fallback", "all": ["a"], "testUrl": "https://www.gstatic.com/generate_204"},
                "Selector": {"type": "Selector", "all": ["a"], "testUrl": ""},
                "Legacy": {"type": "Selector", "all": ["a"]},
                "a": {"type": "Trojan"}
            }
        }"#;

        let topology = serde_json::from_str::<ProxiesResponse>(json)
            .expect("valid proxies JSON")
            .into_topology();
        let url_of = |name: &str| {
            topology
                .groups
                .iter()
                .find(|g| g.name == name)
                .and_then(|g| g.test_url.clone())
        };

        assert_eq!(
            url_of("Custom").as_deref(),
            Some("https://cp.cloudflare.com/")
        );
        assert_eq!(url_of("Defaulted"), None);
        assert_eq!(url_of("Selector"), None);
        assert_eq!(url_of("Legacy"), None);
    }

    #[test]
    fn orders_groups_by_global_all_preserving_profile_declaration_order() {
        let json = r#"{
            "proxies": {
                "GLOBAL": {
                    "name": "GLOBAL",
                    "type": "Selector",
                    "now": "🚀 节点选择",
                    "all": [
                        "DIRECT",
                        "REJECT",
                        "hk-01",
                        "🚀 节点选择",
                        "♻️ 自动选择",
                        "Streaming",
                        "Proxy"
                    ]
                },
                "Proxy": {
                    "name": "Proxy",
                    "type": "Selector",
                    "now": "hk-01",
                    "all": ["hk-01"]
                },
                "Streaming": {
                    "name": "Streaming",
                    "type": "Fallback",
                    "now": "hk-01",
                    "all": ["hk-01"]
                },
                "♻️ 自动选择": {
                    "name": "♻️ 自动选择",
                    "type": "URLTest",
                    "now": "hk-01",
                    "all": ["hk-01"]
                },
                "🚀 节点选择": {
                    "name": "🚀 节点选择",
                    "type": "Selector",
                    "now": "♻️ 自动选择",
                    "all": ["♻️ 自动选择", "hk-01"]
                },
                "AlphaUnlisted": {
                    "name": "AlphaUnlisted",
                    "type": "Selector",
                    "now": "hk-01",
                    "all": ["hk-01"]
                },
                "BetaUnlisted": {
                    "name": "BetaUnlisted",
                    "type": "Selector",
                    "now": "hk-01",
                    "all": ["hk-01"]
                },
                "hk-01": {
                    "name": "hk-01",
                    "type": "VLESS",
                    "udp": true
                }
            }
        }"#;

        let resp: ProxiesResponse = serde_json::from_str(json).expect("valid proxies JSON");
        let topology = resp.into_topology();

        let group_names: Vec<&str> = topology.groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(
            group_names,
            vec![
                "🚀 节点选择",
                "♻️ 自动选择",
                "Streaming",
                "Proxy",
                "AlphaUnlisted",
                "BetaUnlisted",
                "GLOBAL",
            ]
        );
    }

    #[test]
    fn falls_back_to_lexicographical_order_when_global_missing() {
        let json = r#"{
            "proxies": {
                "Zeta": {
                    "name": "Zeta",
                    "type": "Selector",
                    "all": ["DIRECT"]
                },
                "Proxy": {
                    "name": "Proxy",
                    "type": "Selector",
                    "all": ["DIRECT"]
                },
                "Alpha": {
                    "name": "Alpha",
                    "type": "Selector",
                    "all": ["DIRECT"]
                }
            }
        }"#;

        let resp: ProxiesResponse = serde_json::from_str(json).expect("valid proxies JSON");
        let topology = resp.into_topology();

        let group_names: Vec<&str> = topology.groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(group_names, vec!["Alpha", "Proxy", "Zeta"]);
    }

    #[test]
    fn maps_group_kinds_case_insensitively() {
        assert_eq!(map_group_kind("selector"), ProxyGroupKind::Select);
        assert_eq!(map_group_kind("Select"), ProxyGroupKind::Select);
        assert_eq!(map_group_kind("URLTest"), ProxyGroupKind::UrlTest);
        assert_eq!(map_group_kind("Fallback"), ProxyGroupKind::Fallback);
        assert_eq!(map_group_kind("LoadBalance"), ProxyGroupKind::LoadBalance);
        assert_eq!(map_group_kind("Relay"), ProxyGroupKind::Relay);
        assert_eq!(map_group_kind("Direct"), ProxyGroupKind::Direct);
        assert_eq!(map_group_kind("Reject"), ProxyGroupKind::Reject);
        assert_eq!(
            map_group_kind("CustomStrategy"),
            ProxyGroupKind::Unknown("CustomStrategy".into())
        );
    }

    #[test]
    fn parses_rfc3339_timestamps_and_connections_frame() {
        assert_eq!(
            parse_rfc3339_to_unix_ms("2023-11-14T22:13:20.250Z"),
            Some(1_700_000_000_250)
        );
        assert_eq!(
            parse_rfc3339_to_unix_ms("2023-11-15T06:13:20.250+08:00"),
            Some(1_700_000_000_250)
        );

        let frame = r#"{
            "uploadTotal": 100,
            "downloadTotal": 200,
            "connections": [{
                "id": "c-1",
                "metadata": {
                    "network": "tcp",
                    "type": "HTTP",
                    "sourceIP": "127.0.0.1",
                    "sourcePort": "54321",
                    "destinationIP": "1.1.1.1",
                    "destinationPort": "443",
                    "host": "example.com",
                    "process": "chrome.exe",
                    "processPath": "C:\\Program Files\\Google\\Chrome\\chrome.exe",
                    "sniffHost": "sni.example.com"
                },
                "upload": 10,
                "download": 20,
                "start": "2023-11-14T22:13:20.000Z",
                "chains": ["Proxy", "hk-01"],
                "rule": "MATCH",
                "rulePayload": ""
            }]
        }"#;

        let event = parse_telemetry_frame(TelemetryKind::Connections, frame)
            .expect("connections frame parses");
        match event {
            TelemetryEvent::Connections {
                upload_total,
                download_total,
                connections,
            } => {
                assert_eq!(upload_total, 100);
                assert_eq!(download_total, 200);
                assert_eq!(connections.len(), 1);
                assert_eq!(connections[0].destination_port, Some(443));
                assert_eq!(connections[0].source_ip, "127.0.0.1");
                assert_eq!(connections[0].source_port, "54321");
                assert_eq!(connections[0].process, "chrome.exe");
                assert_eq!(
                    connections[0].process_path,
                    "C:\\Program Files\\Google\\Chrome\\chrome.exe"
                );
                assert_eq!(connections[0].sniff_host, "sni.example.com");
                assert_eq!(connections[0].upload_bps, 0);
                assert_eq!(connections[0].download_bps, 0);
                assert_eq!(connections[0].start_unix_ms, 1_700_000_000_000);
            }
            other => panic!("unexpected event variant: {other:?}"),
        }
    }

    #[test]
    fn parses_proxy_providers_excludes_compatible_and_sorts_deterministically() {
        let json = r#"{
            "providers": {
                "default": {
                    "name": "default",
                    "vehicleType": "Compatible",
                    "proxies": [{"name": "inline-node"}]
                },
                "zeta-sub": {
                    "name": "zeta-sub",
                    "vehicleType": "HTTP",
                    "updatedAt": "2026-01-02T03:04:05Z",
                    "proxies": [{"name": "jp-01"}, {"name": "sg-01"}],
                    "subscriptionInfo": {
                        "Upload": 100,
                        "Download": 200,
                        "Total": 10000,
                        "Expire": 1900000000
                    }
                },
                "alpha-file": {
                    "name": "alpha-file",
                    "vehicleType": "File",
                    "proxies": [{"name": "hk-01"}]
                }
            }
        }"#;

        let resp: ProxyProvidersResponse =
            serde_json::from_str(json).expect("valid proxy providers JSON");
        let providers = resp.into_providers();
        assert_eq!(providers.len(), 2);
        assert_eq!(providers[0].name, "alpha-file");
        assert_eq!(providers[0].vehicle_type, "File");
        assert_eq!(providers[0].proxies, vec!["hk-01"]);
        assert_eq!(providers[0].subscription_total, None);

        assert_eq!(providers[1].name, "zeta-sub");
        assert_eq!(providers[1].vehicle_type, "HTTP");
        assert_eq!(providers[1].proxies, vec!["jp-01", "sg-01"]);
        assert_eq!(
            providers[1].updated_at.as_deref(),
            Some("2026-01-02T03:04:05Z")
        );
        assert_eq!(providers[1].subscription_upload, Some(100));
        assert_eq!(providers[1].subscription_download, Some(200));
        assert_eq!(providers[1].subscription_total, Some(10000));
        assert_eq!(providers[1].subscription_expire, Some(1_900_000_000));
    }

    #[test]
    fn parses_dns_query_response_with_answers_and_empty_nxdomain() {
        let json = r#"{
            "Status": 0,
            "TC": false,
            "RD": true,
            "RA": true,
            "Answer": [
                {"name": "example.com.", "type": 1, "TTL": 300, "data": "93.184.216.34"},
                {"name": "example.com.", "type": 28, "TTL": 120, "data": "2606:2800:220:1:248:1893:25c8:1946"}
            ],
            "Comment": "  resolved via DoH  "
        }"#;
        let parsed: DnsQueryResponse = serde_json::from_str(json).expect("valid DNS query JSON");
        let result = parsed.into_dns_query_result();
        assert_eq!(result.status, 0);
        assert_eq!(result.status_label(), "NOERROR");
        assert_eq!(result.comment.as_deref(), Some("resolved via DoH"));
        assert_eq!(result.answers.len(), 2);
        assert_eq!(result.answers[0].name, "example.com.");
        assert_eq!(result.answers[0].record_type, 1);
        assert_eq!(result.answers[0].record_type_label(), "A");
        assert_eq!(result.answers[0].ttl, 300);
        assert_eq!(result.answers[0].data, "93.184.216.34");
        assert_eq!(result.answers[1].record_type_label(), "AAAA");

        let nxdomain: DnsQueryResponse = serde_json::from_str(r#"{"Status": 3, "Answer": null}"#)
            .expect("NXDOMAIN with null Answer must deserialize");
        let nx = nxdomain.into_dns_query_result();
        assert_eq!(nx.status, 3);
        assert_eq!(nx.status_label(), "NXDOMAIN");
        assert!(nx.answers.is_empty());
        assert_eq!(nx.comment, None);
    }

    #[test]
    fn parse_rfc3339_rejects_non_ascii_timestamps_without_panicking() {
        assert_eq!(parse_rfc3339_to_unix_ms("2026-01-02T12:34:中Z"), None);
        assert_eq!(parse_rfc3339_to_unix_ms("2026-01-02T12:34:56+🚀:00"), None);
    }
}
