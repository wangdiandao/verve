//! Mode-aware proxy group selection shared by the Proxies and Overview feature slices and the
//! system tray, kept outside `features/*` so slices never import each other.

use std::collections::HashSet;

use verve_core::kernel::{ProxyGroup, ProxyGroupKind, ProxyMode};

/// Reserved Mihomo built-in global routing group name.
pub const GLOBAL_PROXY_GROUP: &str = "GLOBAL";

/// Maximum depth walked by [`resolve_group_leaf`] to guard against deep or cyclic group chains.
const MAX_GROUP_LEAF_DEPTH: usize = 32;

/// Safety hazard when [`ProxyMode::Global`] routes all traffic to a built-in non-proxy policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalModeSafetyIssue {
    /// `GLOBAL` currently selects `DIRECT` (all traffic bypasses proxies).
    Direct,
    /// `GLOBAL` currently selects `REJECT` or `REJECT-DROP` (all traffic is blackholed).
    Reject,
}

/// Returns `true` when `name` is one of Mihomo's built-in non-probeable policy targets
/// (`DIRECT`, `REJECT`, `REJECT-DROP`, `PASS`, `COMPATIBLE`).
#[must_use]
pub fn is_builtin_proxy(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_uppercase().as_str(),
        "DIRECT" | "REJECT" | "REJECT-DROP" | "PASS" | "COMPATIBLE"
    )
}

/// Resolves a proxy target name through nested proxy groups (`A -> B -> HK-01`) to its terminal
/// leaf node name, breaking cycles safely.
///
/// - If `target` is already a leaf node (not a group name), returns `Some(target.trim())`.
/// - If `target` is a proxy group whose chain terminates at a leaf node (or an unselected child
///   group after at least one hop), returns that terminal name.
/// - Returns `None` if `target` is empty, is a group with no `now` selection, or loops in a cycle.
#[must_use]
pub fn resolve_group_leaf<'a>(target: &'a str, groups: &'a [ProxyGroup]) -> Option<&'a str> {
    let mut current = target.trim();
    if current.is_empty() {
        return None;
    }
    let mut visited = HashSet::new();
    let mut stepped = false;
    for _ in 0..MAX_GROUP_LEAF_DEPTH {
        let Some(group) = groups.iter().find(|g| g.name == current) else {
            return Some(current);
        };
        if !visited.insert(group.name.as_str()) {
            return None;
        }
        let Some(next) = group
            .now
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return if stepped { Some(current) } else { None };
        };
        current = next;
        stepped = true;
    }
    None
}

/// Filters and orders visible proxy groups for the active routing mode along with each group's
/// original index in `groups`, optionally including groups marked `hidden: true`.
#[must_use]
pub fn visible_indexed_groups_for_mode_with_hidden(
    groups: &[ProxyGroup],
    mode: ProxyMode,
    include_hidden: bool,
) -> Vec<(usize, &ProxyGroup)> {
    match mode {
        ProxyMode::Direct => Vec::new(),
        ProxyMode::Global => {
            if let Some((ix, global)) = groups
                .iter()
                .enumerate()
                .find(|(_, g)| g.name == GLOBAL_PROXY_GROUP)
            {
                vec![(ix, global)]
            } else {
                groups
                    .iter()
                    .enumerate()
                    .filter(|(_, g)| include_hidden || !g.hidden)
                    .collect()
            }
        }
        ProxyMode::Rule => {
            let rule_groups: Vec<(usize, &ProxyGroup)> = groups
                .iter()
                .enumerate()
                .filter(|(_, g)| (include_hidden || !g.hidden) && g.name != GLOBAL_PROXY_GROUP)
                .collect();
            if rule_groups.is_empty() {
                groups
                    .iter()
                    .enumerate()
                    .filter(|(_, g)| (include_hidden || !g.hidden) && g.name == GLOBAL_PROXY_GROUP)
                    .collect()
            } else {
                rule_groups
            }
        }
    }
}

/// Filters and orders visible proxy groups for the active routing mode along with each group's
/// original index in `groups`, avoiding a secondary O(N²) lookup when indexing back into
/// `ProxiesSlice::groups`.
#[must_use]
pub fn visible_indexed_groups_for_mode(
    groups: &[ProxyGroup],
    mode: ProxyMode,
) -> Vec<(usize, &ProxyGroup)> {
    visible_indexed_groups_for_mode_with_hidden(groups, mode, false)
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
    visible_indexed_groups_for_mode(groups, mode)
        .into_iter()
        .map(|(_, g)| g)
        .collect()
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

/// Returns the `GLOBAL` proxy group (case-insensitive) when present in `groups`.
#[must_use]
pub fn find_global_proxy_group(groups: &[ProxyGroup]) -> Option<&ProxyGroup> {
    groups
        .iter()
        .find(|g| g.name.eq_ignore_ascii_case(GLOBAL_PROXY_GROUP))
}

/// Detects whether [`ProxyMode::Global`] currently points `GLOBAL` at `DIRECT` (bypass) or
/// `REJECT` / `REJECT-DROP` (traffic blackhole), case-insensitively.
#[must_use]
pub fn global_mode_safety_issue(
    mode: ProxyMode,
    groups: &[ProxyGroup],
) -> Option<GlobalModeSafetyIssue> {
    if mode != ProxyMode::Global {
        return None;
    }
    let now = find_global_proxy_group(groups)?
        .now
        .as_deref()?
        .trim()
        .to_ascii_uppercase();
    match now.as_str() {
        "DIRECT" => Some(GlobalModeSafetyIssue::Direct),
        "REJECT" | "REJECT-DROP" => Some(GlobalModeSafetyIssue::Reject),
        _ => None,
    }
}

/// Returns `true` when the active routing mode is [`ProxyMode::Global`] and the `GLOBAL` group
/// currently selects `DIRECT` (case-insensitive), meaning all traffic silently bypasses proxies.
#[must_use]
pub fn is_global_mode_on_direct(mode: ProxyMode, groups: &[ProxyGroup]) -> bool {
    global_mode_safety_issue(mode, groups) == Some(GlobalModeSafetyIssue::Direct)
}

/// Returns `true` when the active routing mode is [`ProxyMode::Global`] and the `GLOBAL` group
/// currently selects `REJECT` or `REJECT-DROP` (case-insensitive), blackholing all traffic.
#[must_use]
pub fn is_global_mode_on_reject(mode: ProxyMode, groups: &[ProxyGroup]) -> bool {
    global_mode_safety_issue(mode, groups) == Some(GlobalModeSafetyIssue::Reject)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(name: &str, kind: ProxyGroupKind, now: Option<&str>, hidden: bool) -> ProxyGroup {
        ProxyGroup {
            name: name.into(),
            kind,
            now: now.map(str::to_owned),
            fixed: None,
            all: Vec::new(),
            hidden,
            test_url: None,
        }
    }

    #[test]
    fn resolve_group_leaf_walks_nested_groups_and_breaks_cycles() {
        let groups = vec![
            group("A", ProxyGroupKind::Select, Some("B"), false),
            group("B", ProxyGroupKind::UrlTest, Some("HK-01"), false),
            group("C1", ProxyGroupKind::Select, Some("C2"), false),
            group("C2", ProxyGroupKind::Select, Some("C1"), false),
            group("Empty", ProxyGroupKind::Select, None, false),
        ];
        assert_eq!(resolve_group_leaf("A", &groups), Some("HK-01"));
        assert_eq!(resolve_group_leaf("B", &groups), Some("HK-01"));
        assert_eq!(resolve_group_leaf("HK-01", &groups), Some("HK-01"));
        assert_eq!(resolve_group_leaf("C1", &groups), None);
        assert_eq!(resolve_group_leaf("Empty", &groups), None);
        assert_eq!(resolve_group_leaf("", &groups), None);
    }

    #[test]
    fn builtin_proxy_and_global_mode_safety_issue_detect_direct_and_reject() {
        for builtin in [
            "DIRECT",
            "direct",
            "REJECT",
            "reject-drop",
            "PASS",
            "COMPATIBLE",
        ] {
            assert!(is_builtin_proxy(builtin), "{builtin} should be builtin");
        }
        assert!(!is_builtin_proxy("HK-01"));

        let g_direct = vec![group(
            "GLOBAL",
            ProxyGroupKind::Select,
            Some("DIRECT"),
            false,
        )];
        let g_reject = vec![group(
            "GLOBAL",
            ProxyGroupKind::Select,
            Some("REJECT"),
            false,
        )];
        let g_drop = vec![group(
            "GLOBAL",
            ProxyGroupKind::Select,
            Some("reject-drop"),
            false,
        )];
        let g_node = vec![group(
            "GLOBAL",
            ProxyGroupKind::Select,
            Some("HK-01"),
            false,
        )];

        assert_eq!(
            global_mode_safety_issue(ProxyMode::Global, &g_direct),
            Some(GlobalModeSafetyIssue::Direct)
        );
        assert_eq!(
            global_mode_safety_issue(ProxyMode::Global, &g_reject),
            Some(GlobalModeSafetyIssue::Reject)
        );
        assert_eq!(
            global_mode_safety_issue(ProxyMode::Global, &g_drop),
            Some(GlobalModeSafetyIssue::Reject)
        );
        assert_eq!(global_mode_safety_issue(ProxyMode::Global, &g_node), None);
        assert_eq!(global_mode_safety_issue(ProxyMode::Rule, &g_reject), None);
    }

    #[test]
    fn visible_indexed_groups_supports_including_hidden_groups() {
        let groups = vec![
            group("Proxy", ProxyGroupKind::Select, Some("HK-01"), false),
            group("HiddenAuto", ProxyGroupKind::UrlTest, Some("HK-01"), true),
            group("GLOBAL", ProxyGroupKind::Select, Some("Proxy"), false),
        ];
        assert_eq!(
            visible_indexed_groups_for_mode_with_hidden(&groups, ProxyMode::Rule, false).len(),
            1
        );
        assert_eq!(
            visible_indexed_groups_for_mode_with_hidden(&groups, ProxyMode::Rule, true).len(),
            2
        );
    }
}
