//! Pure domain helpers for proxy group filtering, sorting, grid column calculation,
//! and delay-probe configuration resolution.

use std::collections::BTreeMap;
use std::time::Duration;

use verve_core::kernel::{ProxyGroup, ProxyGroupKind, ProxyMode, ProxyNode};

/// Reserved Mihomo built-in global routing group name.
pub const GLOBAL_PROXY_GROUP: &str = "GLOBAL";

const DEFAULT_DELAY_TEST_URL: &str = "http://www.gstatic.com/generate_204";
pub(crate) const DEFAULT_DELAY_TIMEOUT: Duration = Duration::from_secs(5);

/// Ordering strategy applied to members within a proxy group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProxySortMode {
    /// Preserve the original order reported by the proxy kernel.
    #[default]
    Default,
    /// Sort by measured latency ascending, placing untested nodes last.
    Latency,
    /// Sort alphabetically by node name (case-insensitive).
    Name,
}

impl ProxySortMode {
    /// Returns the stable string identifier for UI selection controls.
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Latency => "latency",
            Self::Name => "name",
        }
    }

    /// Parses a [`ProxySortMode`] from its stable string identifier.
    pub fn from_id_str(id: &str) -> Self {
        match id {
            "latency" => Self::Latency,
            "name" => Self::Name,
            _ => Self::Default,
        }
    }

    /// Cycles to the next sort mode (`Default` -> `Latency` -> `Name` -> `Default`).
    pub const fn next(self) -> Self {
        match self {
            Self::Default => Self::Latency,
            Self::Latency => Self::Name,
            Self::Name => Self::Default,
        }
    }

    /// Returns the localized label for this sort mode.
    pub fn localized_label(self) -> String {
        match self {
            Self::Default => rust_i18n::t!("proxies.sort.default").into_owned(),
            Self::Latency => rust_i18n::t!("proxies.sort.latency").into_owned(),
            Self::Name => rust_i18n::t!("proxies.sort.name").into_owned(),
        }
    }
}

/// Computes the responsive card column count for the proxy node grid from the window width.
pub fn compute_grid_columns(viewport_width_px: f32) -> usize {
    if !viewport_width_px.is_finite() || viewport_width_px < 640.0 {
        1
    } else if viewport_width_px < 980.0 {
        2
    } else if viewport_width_px < 1360.0 {
        3
    } else {
        4
    }
}

/// Returns `true` when users can manually switch the active outbound node for `kind`.
pub const fn is_group_selectable(kind: &ProxyGroupKind) -> bool {
    matches!(kind, ProxyGroupKind::Select)
}

/// Returns `true` when an automated proxy group currently has a manually pinned (`fixed`) node.
#[must_use]
pub fn is_group_fixed(group: &ProxyGroup) -> bool {
    !is_group_selectable(&group.kind)
        && group
            .fixed
            .as_deref()
            .is_some_and(|node| !node.trim().is_empty())
}

/// Filters and orders visible proxy groups for the active routing mode (matching Clash Verge Rev).
///
/// - [`ProxyMode::Direct`]: returns an empty list (all traffic bypasses proxy groups).
/// - [`ProxyMode::Global`]: focuses the reserved `GLOBAL` group (falling back to all non-hidden
///   groups when `GLOBAL` is absent from the snapshot).
/// - [`ProxyMode::Rule`]: returns non-hidden profile-ordered groups excluding `GLOBAL` (falling
///   back to a non-hidden `GLOBAL` group only if no other visible groups exist).
#[must_use]
pub fn visible_groups_for_mode(groups: &[ProxyGroup], mode: ProxyMode) -> Vec<&ProxyGroup> {
    match mode {
        ProxyMode::Direct => Vec::new(),
        ProxyMode::Global => {
            if let Some(global) = groups.iter().find(|g| g.name == GLOBAL_PROXY_GROUP) {
                vec![global]
            } else {
                groups.iter().filter(|g| !g.hidden).collect()
            }
        }
        ProxyMode::Rule => {
            let rule_groups: Vec<&ProxyGroup> = groups
                .iter()
                .filter(|g| !g.hidden && g.name != GLOBAL_PROXY_GROUP)
                .collect();
            if rule_groups.is_empty() {
                groups
                    .iter()
                    .filter(|g| !g.hidden && g.name == GLOBAL_PROXY_GROUP)
                    .collect()
            } else {
                rule_groups
            }
        }
    }
}

/// Selects the primary manual [`ProxyGroupKind::Select`] group for the active routing mode.
///
/// Used by the system tray outbound quick-switch submenu so it tracks the first visible
/// profile-ordered selector under Rule mode, `GLOBAL` under Global mode, and hides under Direct.
#[must_use]
pub fn select_primary_selector_group(
    groups: &[ProxyGroup],
    mode: ProxyMode,
) -> Option<&ProxyGroup> {
    visible_groups_for_mode(groups, mode)
        .into_iter()
        .find(|g| g.kind == ProxyGroupKind::Select)
}

/// Filters `members` using case-insensitive substring/fuzzy matching against
/// node name, protocol label, and UDP capability.
pub fn filter_group_members<'a>(
    members: &'a [String],
    nodes: &BTreeMap<String, ProxyNode>,
    query: &str,
) -> Vec<&'a String> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty())
        .collect();

    if tokens.is_empty() {
        return members.iter().collect();
    }

    members
        .iter()
        .filter(|member| {
            let name_lower = member.to_lowercase();
            let node = nodes.get(member.as_str());
            let protocol_lower = node.map(|n| n.protocol.to_lowercase()).unwrap_or_default();
            let supports_udp = node.is_some_and(|n| n.udp);

            tokens.iter().all(|tok| {
                fuzzy_subsequence_match(&name_lower, tok)
                    || (!protocol_lower.is_empty() && protocol_lower.contains(tok.as_str()))
                    || (supports_udp && tok == "udp")
            })
        })
        .collect()
}

/// Sorts filtered proxy group members according to `mode`.
pub fn sort_group_members<'a>(
    mut members: Vec<&'a String>,
    nodes: &BTreeMap<String, ProxyNode>,
    mode: ProxySortMode,
) -> Vec<&'a String> {
    match mode {
        ProxySortMode::Default => members,
        ProxySortMode::Latency => {
            members.sort_by(|a, b| {
                let delay_a = nodes.get(a.as_str()).and_then(|n| n.latest_delay_ms);
                let delay_b = nodes.get(b.as_str()).and_then(|n| n.latest_delay_ms);
                delay_a
                    .is_none()
                    .cmp(&delay_b.is_none())
                    .then_with(|| {
                        delay_a
                            .unwrap_or(u16::MAX)
                            .cmp(&delay_b.unwrap_or(u16::MAX))
                    })
                    .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
                    .then_with(|| a.cmp(b))
            });
            members
        }
        ProxySortMode::Name => {
            members.sort_by(|a, b| {
                a.to_lowercase()
                    .cmp(&b.to_lowercase())
                    .then_with(|| a.cmp(b))
            });
            members
        }
    }
}

fn fuzzy_subsequence_match(haystack_lower: &str, needle_lower: &str) -> bool {
    if haystack_lower.contains(needle_lower) {
        return true;
    }
    let mut needle_chars = needle_lower.chars();
    let Some(mut target) = needle_chars.next() else {
        return true;
    };
    for ch in haystack_lower.chars() {
        if ch == target {
            match needle_chars.next() {
                Some(next) => target = next,
                None => return true,
            }
        }
    }
    false
}

pub(crate) fn resolve_delay_test_url(configured: &str) -> String {
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        DEFAULT_DELAY_TEST_URL.to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub(crate) fn resolve_delay_test_timeout(timeout_ms: u64) -> Duration {
    if timeout_ms > 0 {
        Duration::from_millis(timeout_ms)
    } else {
        DEFAULT_DELAY_TIMEOUT
    }
}

pub(super) fn localized_group_kind(kind: &ProxyGroupKind) -> String {
    match kind {
        ProxyGroupKind::Select => rust_i18n::t!("proxies.kind.select").into_owned(),
        ProxyGroupKind::UrlTest => rust_i18n::t!("proxies.kind.url_test").into_owned(),
        ProxyGroupKind::Fallback => rust_i18n::t!("proxies.kind.fallback").into_owned(),
        ProxyGroupKind::LoadBalance => rust_i18n::t!("proxies.kind.load_balance").into_owned(),
        ProxyGroupKind::Relay => rust_i18n::t!("proxies.kind.relay").into_owned(),
        ProxyGroupKind::Direct => rust_i18n::t!("proxies.kind.direct").into_owned(),
        ProxyGroupKind::Reject => rust_i18n::t!("proxies.kind.reject").into_owned(),
        ProxyGroupKind::Unknown(other) => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_nodes() -> BTreeMap<String, ProxyNode> {
        let mut map = BTreeMap::new();
        map.insert(
            "HK-01".into(),
            ProxyNode {
                name: "HK-01".into(),
                protocol: "vless".into(),
                udp: true,
                latest_delay_ms: Some(45),
                alive: true,
            },
        );
        map.insert(
            "us-west-02".into(),
            ProxyNode {
                name: "us-west-02".into(),
                protocol: "trojan".into(),
                udp: false,
                latest_delay_ms: Some(180),
                alive: true,
            },
        );
        map.insert(
            "JP-Tokyo-01".into(),
            ProxyNode {
                name: "JP-Tokyo-01".into(),
                protocol: "Shadowsocks".into(),
                udp: true,
                latest_delay_ms: Some(28),
                alive: true,
            },
        );
        map.insert(
            "SG-Untested".into(),
            ProxyNode {
                name: "SG-Untested".into(),
                protocol: "vmess".into(),
                udp: false,
                latest_delay_ms: None,
                alive: true,
            },
        );
        map
    }

    #[test]
    fn filter_matches_case_insensitively_by_name_fuzzy_protocol_and_udp() {
        let nodes = sample_nodes();
        let members: Vec<String> = vec![
            "HK-01".into(),
            "us-west-02".into(),
            "JP-Tokyo-01".into(),
            "SG-Untested".into(),
        ];

        assert_eq!(filter_group_members(&members, &nodes, "").len(), 4);
        assert_eq!(filter_group_members(&members, &nodes, "   ").len(), 4);
        assert_eq!(
            filter_group_members(&members, &nodes, "hk"),
            vec![&members[0]]
        );
        assert_eq!(
            filter_group_members(&members, &nodes, "jp1"),
            vec![&members[2]]
        );
        assert_eq!(
            filter_group_members(&members, &nodes, "SHADOWSOCKS"),
            vec![&members[2]]
        );
        assert_eq!(
            filter_group_members(&members, &nodes, "us troj"),
            vec![&members[1]]
        );
        assert_eq!(
            filter_group_members(&members, &nodes, "udp"),
            vec![&members[0], &members[2]]
        );
        assert!(filter_group_members(&members, &nodes, "nonexistent-zz").is_empty());
    }

    #[test]
    fn sort_orders_default_latency_with_untested_last_and_name() {
        let nodes = sample_nodes();
        let members: Vec<String> = vec![
            "SG-Untested".into(),
            "us-west-02".into(),
            "HK-01".into(),
            "JP-Tokyo-01".into(),
            "DIRECT".into(),
        ];
        let refs: Vec<&String> = members.iter().collect();

        let default_sorted = sort_group_members(refs.clone(), &nodes, ProxySortMode::Default);
        let default_names: Vec<&str> = default_sorted.iter().map(|s| s.as_str()).collect();
        assert_eq!(
            default_names,
            vec![
                "SG-Untested",
                "us-west-02",
                "HK-01",
                "JP-Tokyo-01",
                "DIRECT"
            ]
        );

        let latency_sorted = sort_group_members(refs.clone(), &nodes, ProxySortMode::Latency);
        let latency_names: Vec<&str> = latency_sorted.iter().map(|s| s.as_str()).collect();
        assert_eq!(
            latency_names,
            vec![
                "JP-Tokyo-01",
                "HK-01",
                "us-west-02",
                "DIRECT",
                "SG-Untested"
            ]
        );

        let name_sorted = sort_group_members(refs, &nodes, ProxySortMode::Name);
        let alpha_names: Vec<&str> = name_sorted.iter().map(|s| s.as_str()).collect();
        assert_eq!(
            alpha_names,
            vec![
                "DIRECT",
                "HK-01",
                "JP-Tokyo-01",
                "SG-Untested",
                "us-west-02"
            ]
        );
    }

    #[test]
    fn responsive_grid_columns_and_timeout_resolution() {
        assert_eq!(compute_grid_columns(0.0), 1);
        assert_eq!(compute_grid_columns(f32::NAN), 1);
        assert_eq!(compute_grid_columns(500.0), 1);
        assert_eq!(compute_grid_columns(640.0), 2);
        assert_eq!(compute_grid_columns(980.0), 3);
        assert_eq!(compute_grid_columns(1360.0), 4);

        assert_eq!(resolve_delay_test_timeout(0), DEFAULT_DELAY_TIMEOUT);
        assert_eq!(
            resolve_delay_test_timeout(2500),
            Duration::from_millis(2500)
        );
    }

    #[test]
    fn sort_mode_round_trips_and_cycles() {
        assert_eq!(ProxySortMode::Default.next(), ProxySortMode::Latency);
        assert_eq!(ProxySortMode::Latency.next(), ProxySortMode::Name);
        assert_eq!(ProxySortMode::Name.next(), ProxySortMode::Default);

        for mode in [
            ProxySortMode::Default,
            ProxySortMode::Latency,
            ProxySortMode::Name,
        ] {
            assert_eq!(ProxySortMode::from_id_str(mode.id_str()), mode);
        }
        assert_eq!(
            ProxySortMode::from_id_str("unknown"),
            ProxySortMode::Default
        );
    }

    #[test]
    fn filters_visible_groups_and_primary_selector_by_proxy_mode() {
        let groups = vec![
            ProxyGroup {
                name: "Hidden".into(),
                kind: ProxyGroupKind::Select,
                now: Some("hk-01".into()),
                fixed: None,
                all: vec!["hk-01".into()],
                hidden: true,
            },
            ProxyGroup {
                name: "♻️ 自动选择".into(),
                kind: ProxyGroupKind::UrlTest,
                now: Some("hk-01".into()),
                fixed: None,
                all: vec!["hk-01".into()],
                hidden: false,
            },
            ProxyGroup {
                name: "🚀 节点选择".into(),
                kind: ProxyGroupKind::Select,
                now: Some("♻️ 自动选择".into()),
                fixed: None,
                all: vec!["♻️ 自动选择".into(), "hk-01".into()],
                hidden: false,
            },
            ProxyGroup {
                name: "GLOBAL".into(),
                kind: ProxyGroupKind::Select,
                now: Some("🚀 节点选择".into()),
                fixed: None,
                all: vec!["🚀 节点选择".into(), "DIRECT".into()],
                hidden: false,
            },
        ];

        let rule_names: Vec<&str> = visible_groups_for_mode(&groups, ProxyMode::Rule)
            .into_iter()
            .map(|g| g.name.as_str())
            .collect();
        assert_eq!(rule_names, vec!["♻️ 自动选择", "🚀 节点选择"]);
        assert_eq!(
            select_primary_selector_group(&groups, ProxyMode::Rule).map(|g| g.name.as_str()),
            Some("🚀 节点选择")
        );

        let global_names: Vec<&str> = visible_groups_for_mode(&groups, ProxyMode::Global)
            .into_iter()
            .map(|g| g.name.as_str())
            .collect();
        assert_eq!(global_names, vec!["GLOBAL"]);
        assert_eq!(
            select_primary_selector_group(&groups, ProxyMode::Global).map(|g| g.name.as_str()),
            Some("GLOBAL")
        );

        assert!(visible_groups_for_mode(&groups, ProxyMode::Direct).is_empty());
        assert!(select_primary_selector_group(&groups, ProxyMode::Direct).is_none());

        // Rule mode falls back to GLOBAL when no non-GLOBAL visible groups exist.
        let global_only = vec![groups[3].clone()];
        let fallback_rule: Vec<&str> = visible_groups_for_mode(&global_only, ProxyMode::Rule)
            .into_iter()
            .map(|g| g.name.as_str())
            .collect();
        assert_eq!(fallback_rule, vec!["GLOBAL"]);

        // Global mode falls back to visible groups when GLOBAL is absent.
        let without_global = vec![groups[1].clone(), groups[2].clone()];
        let fallback_global: Vec<&str> =
            visible_groups_for_mode(&without_global, ProxyMode::Global)
                .into_iter()
                .map(|g| g.name.as_str())
                .collect();
        assert_eq!(fallback_global, vec!["♻️ 自动选择", "🚀 节点选择"]);
    }
}
