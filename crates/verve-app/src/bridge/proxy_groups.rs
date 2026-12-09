//! Mode-aware proxy group selection shared by the Proxies and Overview feature slices and the
//! system tray, kept outside `features/*` so slices never import each other.

use verve_core::kernel::{ProxyGroup, ProxyGroupKind, ProxyMode};

/// Reserved Mihomo built-in global routing group name.
pub const GLOBAL_PROXY_GROUP: &str = "GLOBAL";

/// Filters and orders visible proxy groups for the active routing mode along with each group's
/// original index in `groups`, avoiding a secondary O(N²) lookup when indexing back into
/// `ProxiesSlice::groups`.
#[must_use]
pub fn visible_indexed_groups_for_mode(
    groups: &[ProxyGroup],
    mode: ProxyMode,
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
                    .filter(|(_, g)| !g.hidden)
                    .collect()
            }
        }
        ProxyMode::Rule => {
            let rule_groups: Vec<(usize, &ProxyGroup)> = groups
                .iter()
                .enumerate()
                .filter(|(_, g)| !g.hidden && g.name != GLOBAL_PROXY_GROUP)
                .collect();
            if rule_groups.is_empty() {
                groups
                    .iter()
                    .enumerate()
                    .filter(|(_, g)| !g.hidden && g.name == GLOBAL_PROXY_GROUP)
                    .collect()
            } else {
                rule_groups
            }
        }
    }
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

/// Returns `true` when the active routing mode is [`ProxyMode::Global`] and the `GLOBAL` group
/// currently selects `DIRECT` (case-insensitive), meaning all traffic silently bypasses proxies.
#[must_use]
pub fn is_global_mode_on_direct(mode: ProxyMode, groups: &[ProxyGroup]) -> bool {
    if mode != ProxyMode::Global {
        return false;
    }
    find_global_proxy_group(groups)
        .and_then(|g| g.now.as_deref())
        .is_some_and(|now| now.trim().eq_ignore_ascii_case("DIRECT"))
}
