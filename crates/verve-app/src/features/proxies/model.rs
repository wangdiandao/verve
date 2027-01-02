//! Pure domain helpers for proxy group filtering, sorting, grid column calculation,
//! and delay-probe configuration resolution.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use verve_core::config::{DEFAULT_DELAY_TEST_TIMEOUT_MS, DEFAULT_DELAY_TEST_URL};
use verve_core::kernel::{ProxyDelayState, ProxyGroup, ProxyGroupKind, ProxyNode};

pub use crate::bridge::proxy_groups::{
    GLOBAL_PROXY_GROUP, GlobalModeSafetyIssue, global_mode_safety_issue, is_builtin_proxy,
    resolve_group_leaf, select_primary_selector_group, visible_groups_for_mode,
};

pub(crate) const DEFAULT_DELAY_TIMEOUT: Duration =
    Duration::from_millis(DEFAULT_DELAY_TEST_TIMEOUT_MS);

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

/// Returns `true` when an automated proxy group supports manually pinning (`fixed`) a node via
/// `select_proxy` (`URLTest`, `Fallback`, or `Smart`).
pub const fn is_group_pinnable(kind: &ProxyGroupKind) -> bool {
    matches!(
        kind,
        ProxyGroupKind::UrlTest | ProxyGroupKind::Fallback | ProxyGroupKind::Smart
    )
}

/// Returns `true` when clicking a member tile in a group of `kind` dispatches `select_proxy`
/// (either manual switching for `Select` or pinning `fixed` for `URLTest`/`Fallback`/`Smart`).
pub const fn is_group_clickable(kind: &ProxyGroupKind) -> bool {
    is_group_selectable(kind) || is_group_pinnable(kind)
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

/// Threshold in seconds (`30m`) after which a measured latency badge is visually dimmed as stale.
pub const DELAY_STALE_THRESHOLD_SECS: i64 = 30 * 60;

/// Maximum number of dynamic protocol quick-filter chips surfaced below the search bar.
pub const MAX_PROTOCOL_FILTER_CHIPS: usize = 6;

/// Combined search query and quick-filter chip criteria applied across visible proxy groups.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProxyMemberFilter {
    /// Free-text query (multi-word AND across name, protocol, `udp`, and `dialer_proxy`).
    pub query: String,
    /// When `true`, keeps only nodes whose resolved [`ProxyDelayState`] is [`ProxyDelayState::Measured`].
    pub reachable_only: bool,
    /// When `true`, keeps only nodes with UDP relay enabled.
    pub udp_only: bool,
    /// When `Some`, keeps only nodes whose protocol matches (case-insensitive).
    pub protocol: Option<String>,
}

impl ProxyMemberFilter {
    /// Returns `true` when any text query or quick-filter chip is active.
    pub fn is_active(&self) -> bool {
        !self.query.trim().is_empty()
            || self.reachable_only
            || self.udp_only
            || self
                .protocol
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty())
    }
}

/// Extracts up to [`MAX_PROTOCOL_FILTER_CHIPS`] protocols sorted by descending frequency across
/// unique leaf nodes referenced by `visible_groups`. Returns an empty `Vec` when fewer than 2
/// distinct protocols exist so single-protocol subscriptions avoid redundant filter chips.
pub fn extract_top_protocols(
    visible_groups: &[(usize, &ProxyGroup)],
    nodes: &BTreeMap<String, ProxyNode>,
) -> Vec<String> {
    let mut seen_nodes: HashSet<&str> = HashSet::new();
    let mut counts: HashMap<String, (usize, String)> = HashMap::new();
    for (_, group) in visible_groups {
        for member in &group.all {
            if !seen_nodes.insert(member.as_str()) {
                continue;
            }
            let Some(node) = nodes.get(member.as_str()) else {
                continue;
            };
            let trimmed = node.protocol.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = trimmed.to_ascii_lowercase();
            counts
                .entry(key)
                .and_modify(|(count, _)| *count += 1)
                .or_insert_with(|| (1, trimmed.to_owned()));
        }
    }
    if counts.len() < 2 {
        return Vec::new();
    }
    let mut entries: Vec<(usize, String, String)> = counts
        .into_iter()
        .map(|(key, (count, display))| (count, key, display))
        .collect();
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    entries
        .into_iter()
        .take(MAX_PROTOCOL_FILTER_CHIPS)
        .map(|(_, _, display)| display)
        .collect()
}

/// Returns `true` when `tested_at_unix_secs` is older than [`DELAY_STALE_THRESHOLD_SECS`] relative
/// to `now_unix_secs`.
#[must_use]
pub const fn is_delay_stale(tested_at_unix_secs: Option<i64>, now_unix_secs: i64) -> bool {
    match tested_at_unix_secs {
        Some(ts) if ts > 0 && now_unix_secs > ts => {
            now_unix_secs.saturating_sub(ts) > DELAY_STALE_THRESHOLD_SECS
        }
        _ => false,
    }
}

/// Formats a relative age string (e.g. `"刚刚"`, `"5 分钟前"`, `"2h ago"`) for a latency probe
/// timestamp without scheduling any background timers.
pub fn format_delay_age(tested_at_unix_secs: i64, now_unix_secs: i64) -> String {
    let elapsed = now_unix_secs.saturating_sub(tested_at_unix_secs).max(0);
    if elapsed < 60 {
        rust_i18n::t!("proxies.delay.just_now").into_owned()
    } else if elapsed < 3600 {
        rust_i18n::t!("proxies.delay.mins_ago", mins = elapsed / 60).into_owned()
    } else if elapsed < 86_400 {
        rust_i18n::t!("proxies.delay.hours_ago", hours = elapsed / 3600).into_owned()
    } else {
        rust_i18n::t!("proxies.delay.days_ago", days = elapsed / 86_400).into_owned()
    }
}

/// Filters `members` using case-insensitive substring/fuzzy matching against
/// node name, protocol label, `dialer-proxy`, and UDP capability.
pub fn filter_group_members<'a>(
    members: &'a [String],
    nodes: &BTreeMap<String, ProxyNode>,
    query: &str,
) -> Vec<&'a String> {
    let filter = ProxyMemberFilter {
        query: query.to_owned(),
        ..Default::default()
    };
    filter_group_members_with_options(members, &[], nodes, &filter)
}

/// Filters `members` using combined text query and quick-filter chip criteria (`reachable_only`,
/// `udp_only`, `protocol`), resolving nested group members via `all_groups`.
pub fn filter_group_members_with_options<'a>(
    members: &'a [String],
    all_groups: &[ProxyGroup],
    nodes: &BTreeMap<String, ProxyNode>,
    filter: &ProxyMemberFilter,
) -> Vec<&'a String> {
    let tokens: Vec<String> = filter
        .query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty())
        .collect();
    let proto_filter = filter
        .protocol
        .as_deref()
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty());

    if tokens.is_empty() && !filter.reachable_only && !filter.udp_only && proto_filter.is_none() {
        return members.iter().collect();
    }

    members
        .iter()
        .filter(|member| {
            let node = nodes.get(member.as_str()).or_else(|| {
                if all_groups.is_empty() {
                    return None;
                }
                resolve_group_leaf(member, all_groups).and_then(|leaf| nodes.get(leaf))
            });

            if filter.reachable_only
                && !node.is_some_and(|n| n.effective_delay_state().is_measured())
            {
                return false;
            }
            if filter.udp_only && !node.is_some_and(|n| n.udp) {
                return false;
            }
            if let Some(ref wanted_proto) = proto_filter {
                let matches_proto = node.is_some_and(|n| {
                    n.protocol
                        .trim()
                        .eq_ignore_ascii_case(wanted_proto.as_str())
                });
                if !matches_proto {
                    return false;
                }
            }
            if tokens.is_empty() {
                return true;
            }

            let name_lower = if member.is_ascii() {
                std::borrow::Cow::Borrowed(member.as_str())
            } else {
                std::borrow::Cow::Owned(member.to_lowercase())
            };
            let protocol_lower = node.map(|n| n.protocol.to_lowercase()).unwrap_or_default();
            let dialer_lower = node
                .and_then(|n| n.dialer_proxy.as_deref())
                .map(str::to_lowercase)
                .unwrap_or_default();
            let supports_udp = node.is_some_and(|n| n.udp);

            tokens.iter().all(|tok| {
                fuzzy_subsequence_match(&name_lower, tok)
                    || (!protocol_lower.is_empty() && protocol_lower.contains(tok.as_str()))
                    || (!dialer_lower.is_empty() && dialer_lower.contains(tok.as_str()))
                    || (supports_udp && tok == "udp")
            })
        })
        .collect()
}

/// Zero-allocation case-insensitive string comparator with an ASCII fast path.
#[inline]
fn cmp_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        for (&ba, &bb) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
            let ord = ba.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase());
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        return a.len().cmp(&b.len());
    }
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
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
            // Compute one tree lookup per member, independent of the comparator count.
            let rank = |name: &str| -> (u8, u16) {
                match nodes
                    .get(name)
                    .map_or(ProxyDelayState::Untested, ProxyNode::effective_delay_state)
                {
                    ProxyDelayState::Measured { delay_ms } => (0, delay_ms),
                    ProxyDelayState::Untested => (1, u16::MAX),
                    ProxyDelayState::Timeout | ProxyDelayState::Error => (2, u16::MAX),
                }
            };
            let mut ranked: Vec<_> = members.iter().map(|&name| (rank(name), name)).collect();
            ranked.sort_unstable_by(|(ka, a), (kb, b)| {
                ka.cmp(kb)
                    .then_with(|| cmp_ignore_case(a, b))
                    .then_with(|| a.cmp(b))
            });
            for (slot, (_, member)) in members.iter_mut().zip(ranked) {
                *slot = member;
            }
            members
        }
        ProxySortMode::Name => {
            members.sort_by(|a, b| cmp_ignore_case(a, b).then_with(|| a.cmp(b)));
            members
        }
    }
}

fn fuzzy_subsequence_match(haystack_lower: &str, needle_lower: &str) -> bool {
    if haystack_lower.is_ascii() {
        let mut available = haystack_lower.bytes();
        return needle_lower
            .bytes()
            .all(|target| available.any(|ch| ch.to_ascii_lowercase() == target));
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

/// One row of the virtualized proxies list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyListRow {
    /// Spacing between two group cards.
    Gap,
    /// Group card header; `last` when the card has no node rows below it.
    Header {
        /// Index into [`ProxyListLayout::groups`].
        group: usize,
        /// Whether this header closes the card (collapsed or no matching members).
        last: bool,
    },
    /// Up to `columns` node cards of one group: `members[start..end]`.
    Nodes {
        /// Index into [`ProxyListLayout::groups`].
        group: usize,
        /// First member index (inclusive) within the group's arranged members.
        start: usize,
        /// Last member index (exclusive).
        end: usize,
        /// Whether this row closes the card.
        last: bool,
    },
}

/// Height in pixels of a [`ProxyListRow::Gap`] row.
pub const PROXY_GAP_ROW_HEIGHT: f32 = 16.0;
/// Height in pixels of a [`ProxyListRow::Header`] row.
pub const PROXY_HEADER_ROW_HEIGHT: f32 = 60.0;
/// Height in pixels of a node card.
pub const PROXY_NODE_CARD_HEIGHT: f32 = 82.0;
/// Height in pixels of a [`ProxyListRow::Nodes`] row (card plus spacing below it).
pub const PROXY_NODE_ROW_HEIGHT: f32 = PROXY_NODE_CARD_HEIGHT + 10.0;
/// Extra bottom padding of the row that closes a group card.
pub const PROXY_CARD_BOTTOM_PADDING: f32 = 12.0;
/// Distance below the top of the viewport used by scroll-spy to decide which group owns the
/// viewport. Keeping this smaller than [`PROXY_HEADER_ROW_HEIGHT`] preserves accuracy for
/// collapsed groups while advancing cleanly once only a previous group's bottom edge peeks in.
pub const SCROLL_SPY_ANCHOR_OFFSET_PX: f32 = 24.0;
/// Tolerance in pixels for treating the virtualized list as scrolled to its bottom edge.
pub const SCROLL_SPY_BOTTOM_EPSILON_PX: f32 = 2.0;

impl ProxyListRow {
    /// Fixed pixel height of this row, required by the virtual list.
    pub fn height(self) -> f32 {
        match self {
            Self::Gap => PROXY_GAP_ROW_HEIGHT,
            Self::Header { .. } => PROXY_HEADER_ROW_HEIGHT,
            Self::Nodes { last, .. } => {
                PROXY_NODE_ROW_HEIGHT + if last { PROXY_CARD_BOTTOM_PADDING } else { 0.0 }
            }
        }
    }
}

/// A visible group with its filtered and sorted members.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrangedGroup {
    /// Index of the group in `ProxiesSlice::groups` (stable while the topology is unchanged).
    pub source_index: usize,
    /// Display position among the visible groups, used for stable element IDs.
    pub display_index: usize,
    /// Group name.
    pub name: String,
    /// Members after search filtering and sorting.
    pub members: Vec<String>,
    /// Number of members before filtering.
    pub total: usize,
}

/// Inputs that decide the list layout; when unchanged the cached rows are reused and only
/// live values (selected node, pinned node, latency badges) are re-read at render time.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProxyLayoutKey {
    /// Fingerprint of the visible groups' names, members, and member protocol / UDP / dialer-proxy metadata.
    pub topology: u64,
    /// Fingerprint of member delay states, only for groups sorted by latency or when
    /// `filter_reachable` is active (`0` otherwise); locked while a group has probes in flight.
    pub latency: u64,
    /// Trimmed search query.
    pub query: String,
    /// Whether the `Reachable` quick-filter chip is active.
    pub filter_reachable: bool,
    /// Whether the `UDP` quick-filter chip is active.
    pub filter_udp: bool,
    /// Selected protocol quick-filter chip (canonical lowercase), if any.
    pub filter_protocol: Option<String>,
    /// Fingerprint of per-group sort modes.
    pub sorts: u64,
    /// Fingerprint of collapsed group names.
    pub collapsed: u64,
    /// Node columns per row.
    pub columns: usize,
}

/// Flattened rows of the proxies list, cached by [`ProxyLayoutKey`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProxyListLayout {
    /// Key the layout was built for.
    pub key: ProxyLayoutKey,
    /// Groups with arranged members, in display order (groups hidden by search are omitted).
    pub groups: Vec<ArrangedGroup>,
    /// Flattened rows.
    pub rows: Vec<ProxyListRow>,
    /// Precomputed total pixel height (`f32::to_bits`) for O(1) scroll bounds queries.
    total_height_bits: u32,
    /// Precomputed cumulative vertical offset (`f32::to_bits`) of each row for O(1) lookup.
    row_offsets_bits: Vec<u32>,
    /// Precomputed `(group_ix, bottom_y_bits)` in ascending Y order for O(log G) scroll-spy.
    group_end_ys_bits: Vec<(usize, u32)>,
}

impl ProxyListLayout {
    /// Pixel heights of every row, in order.
    pub fn row_heights(&self) -> Vec<f32> {
        self.rows.iter().map(|row| row.height()).collect()
    }

    /// Total pixel height of all rows in this layout (excluding list container padding).
    #[inline]
    pub fn total_height(&self) -> f32 {
        f32::from_bits(self.total_height_bits)
    }

    /// Cumulative vertical pixel offset of `row_ix` from the top of the list.
    #[inline]
    pub fn row_offset_y(&self, row_ix: usize) -> Option<f32> {
        self.row_offsets_bits
            .get(row_ix)
            .copied()
            .map(f32::from_bits)
    }

    /// Maximum positive vertical scroll distance for the given viewport height and bottom padding.
    pub fn max_scroll_y(&self, viewport_height_px: f32, bottom_padding_px: f32) -> f32 {
        let viewport = if viewport_height_px.is_finite() {
            viewport_height_px.max(0.0)
        } else {
            0.0
        };
        let padding = if bottom_padding_px.is_finite() {
            bottom_padding_px.max(0.0)
        } else {
            0.0
        };
        (self.total_height() + padding - viewport).max(0.0)
    }

    /// Converts a GPUI scroll handle `offset().y` (`<= 0.0` as the user scrolls down) into a
    /// clamped positive scroll-top distance in pixels.
    pub fn clamped_scroll_top(
        &self,
        raw_offset_y: f32,
        viewport_height_px: f32,
        bottom_padding_px: f32,
    ) -> f32 {
        let raw_top = if raw_offset_y.is_finite() {
            (-raw_offset_y).max(0.0)
        } else {
            0.0
        };
        if viewport_height_px.is_finite() && viewport_height_px > 0.0 {
            raw_top.min(self.max_scroll_y(viewport_height_px, bottom_padding_px))
        } else {
            raw_top
        }
    }

    /// Resolves which arranged proxy group should be highlighted by scroll-spy for a positive
    /// `scroll_top_px` offset, viewport height, and list bottom padding.
    pub fn active_group_at_scroll(
        &self,
        scroll_top_px: f32,
        viewport_height_px: f32,
        bottom_padding_px: f32,
    ) -> Option<&str> {
        if self.groups.is_empty() || self.rows.is_empty() {
            return None;
        }
        if self.groups.len() == 1 {
            return Some(self.groups[0].name.as_str());
        }

        let viewport = if viewport_height_px.is_finite() {
            viewport_height_px.max(0.0)
        } else {
            0.0
        };
        let max_scroll = self.max_scroll_y(viewport, bottom_padding_px);
        let scroll_top = if scroll_top_px.is_finite() {
            let top = scroll_top_px.max(0.0);
            if viewport > 0.0 {
                top.min(max_scroll)
            } else {
                top
            }
        } else {
            0.0
        };

        // Highlight the final group when the list can scroll and has reached its bottom edge,
        // even if that group is shorter than the viewport.
        if viewport > 0.0
            && max_scroll > SCROLL_SPY_BOTTOM_EPSILON_PX
            && scroll_top >= max_scroll - SCROLL_SPY_BOTTOM_EPSILON_PX
        {
            return self.groups.last().map(|g| g.name.as_str());
        }

        let probe_y = scroll_top + SCROLL_SPY_ANCHOR_OFFSET_PX;
        // O(log G) binary search over precomputed ascending group bottom offsets: find the first
        // group whose bottom edge extends strictly below `probe_y`.
        let span_ix = self
            .group_end_ys_bits
            .partition_point(|&(_, end_y_bits)| f32::from_bits(end_y_bits) <= probe_y);
        if let Some(&(group_ix, _)) = self.group_end_ys_bits.get(span_ix) {
            return self.groups.get(group_ix).map(|g| g.name.as_str());
        }
        self.groups.last().map(|g| g.name.as_str())
    }

    /// Row index showing `member` of the group named `group`, or the group header when the
    /// member is not shown (collapsed or filtered out).
    pub fn row_of(&self, group: &str, member: Option<&str>) -> Option<usize> {
        let group_ix = self.groups.iter().position(|g| g.name == group)?;
        let member_ix =
            member.and_then(|m| self.groups[group_ix].members.iter().position(|n| n == m));
        self.rows
            .iter()
            .position(|row| match (*row, member_ix) {
                (
                    ProxyListRow::Nodes {
                        group, start, end, ..
                    },
                    Some(ix),
                ) => group == group_ix && (start..end).contains(&ix),
                _ => false,
            })
            .or_else(|| {
                self.rows.iter().position(
                    |row| matches!(*row, ProxyListRow::Header { group, .. } if group == group_ix),
                )
            })
    }
}

fn hash_of(value: &impl std::hash::Hash) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    BuildHasherDefault::<DefaultHasher>::default().hash_one(value)
}

/// Fingerprint of everything in `groups` / `nodes` that affects row layout, excluding live
/// values (selected node, pinned node, latency) so delay updates never rebuild the rows.
pub fn proxy_topology_fingerprint(
    groups: &[(usize, &ProxyGroup)],
    nodes: &BTreeMap<String, ProxyNode>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    for (index, group) in groups {
        index.hash(&mut hasher);
        group.name.hash(&mut hasher);
        group.all.hash(&mut hasher);
        for member in &group.all {
            if let Some(node) = nodes.get(member) {
                node.protocol.hash(&mut hasher);
                node.udp.hash(&mut hasher);
                node.dialer_proxy.hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

/// Builds the layout key for the current inputs (with empty quick-filter chips).
///
/// A group sorted by latency keeps its order while any of its members is in `testing`: its
/// latencies stay out of the key until the test finishes, so streamed results do not reshuffle
/// the cards mid-test.
#[allow(clippy::too_many_arguments)]
pub fn proxy_layout_key(
    groups: &[(usize, &ProxyGroup)],
    nodes: &BTreeMap<String, ProxyNode>,
    testing: &BTreeSet<String>,
    topology: u64,
    query: &str,
    sort_of: &dyn Fn(&str) -> ProxySortMode,
    collapsed: &HashSet<String>,
    columns: usize,
) -> ProxyLayoutKey {
    let filter = ProxyMemberFilter {
        query: query.to_owned(),
        ..Default::default()
    };
    proxy_layout_key_with_filter(
        groups,
        &[],
        nodes,
        testing,
        topology,
        &filter,
        sort_of,
        collapsed,
        columns,
    )
}

/// Builds the layout key for the current inputs including quick-filter chips (`filter_reachable`,
/// `filter_udp`, `filter_protocol`).
///
/// Both latency-sorted groups and `filter_reachable` lock their layout while any member of a group
/// is in `testing`, preventing cards from reshuffling or vanishing mid-batch.
#[allow(clippy::too_many_arguments)]
pub fn proxy_layout_key_with_filter(
    groups: &[(usize, &ProxyGroup)],
    all_groups: &[ProxyGroup],
    nodes: &BTreeMap<String, ProxyNode>,
    testing: &BTreeSet<String>,
    topology: u64,
    filter: &ProxyMemberFilter,
    sort_of: &dyn Fn(&str) -> ProxySortMode,
    collapsed: &HashSet<String>,
    columns: usize,
) -> ProxyLayoutKey {
    layout_key_reusing_delays(
        groups, all_groups, nodes, testing, topology, filter, sort_of, collapsed, columns, None,
    )
}

/// Pass the previous key only for an unchanged proxy revision and visible group set.
#[allow(clippy::too_many_arguments)]
pub(super) fn layout_key_reusing_delays(
    groups: &[(usize, &ProxyGroup)],
    all_groups: &[ProxyGroup],
    nodes: &BTreeMap<String, ProxyNode>,
    testing: &BTreeSet<String>,
    topology: u64,
    filter: &ProxyMemberFilter,
    sort_of: &dyn Fn(&str) -> ProxySortMode,
    collapsed: &HashSet<String>,
    columns: usize,
    previous: Option<&ProxyLayoutKey>,
) -> ProxyLayoutKey {
    use std::hash::{Hash, Hasher};
    let mut sorts_hasher = std::hash::DefaultHasher::new();
    groups.len().hash(&mut sorts_hasher);
    for (_, g) in groups {
        g.name.hash(&mut sorts_hasher);
        sort_of(&g.name).id_str().hash(&mut sorts_hasher);
    }
    let sorts = sorts_hasher.finish();
    let latency = match previous {
        Some(key) if key.sorts == sorts && key.filter_reachable == filter.reachable_only => {
            key.latency
        }
        _ => latency_fingerprint(
            groups,
            all_groups,
            nodes,
            testing,
            filter.reachable_only,
            sort_of,
        ),
    };
    let collapsed_hash = if collapsed.is_empty() {
        0
    } else {
        let mut collapsed_names: Vec<&str> = collapsed.iter().map(String::as_str).collect();
        collapsed_names.sort_unstable();
        hash_of(&collapsed_names)
    };

    let filter_protocol = filter
        .protocol
        .as_deref()
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty());

    ProxyLayoutKey {
        topology,
        latency,
        query: filter.query.trim().to_owned(),
        filter_reachable: filter.reachable_only,
        filter_udp: filter.udp_only,
        filter_protocol,
        sorts,
        collapsed: collapsed_hash,
        columns: columns.max(1),
    }
}

fn latency_fingerprint(
    groups: &[(usize, &ProxyGroup)],
    all_groups: &[ProxyGroup],
    nodes: &BTreeMap<String, ProxyNode>,
    testing: &BTreeSet<String>,
    reachable_only: bool,
    sort_of: &dyn Fn(&str) -> ProxySortMode,
) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut latency_hasher = std::hash::DefaultHasher::new();
    let mut tracks_latency = false;
    let any_testing = !testing.is_empty();

    for (_, g) in groups {
        let mode = sort_of(&g.name);

        if mode == ProxySortMode::Latency || reachable_only {
            tracks_latency = true;
            g.name.hash(&mut latency_hasher);
            let under_test = any_testing
                && g.all.iter().any(|m| {
                    testing.contains(m)
                        || (!all_groups.is_empty()
                            && !nodes.contains_key(m)
                            && resolve_group_leaf(m, all_groups)
                                .is_some_and(|leaf| testing.contains(leaf)))
                });
            under_test.hash(&mut latency_hasher);
            if !under_test {
                g.all.len().hash(&mut latency_hasher);
                for m in &g.all {
                    let node = nodes.get(m).or_else(|| {
                        (!all_groups.is_empty())
                            .then(|| resolve_group_leaf(m, all_groups))
                            .flatten()
                            .and_then(|leaf| nodes.get(leaf))
                    });
                    node.map(ProxyNode::effective_delay_state)
                        .hash(&mut latency_hasher);
                }
            }
        }
    }

    if tracks_latency {
        latency_hasher.finish()
    } else {
        0
    }
}

/// Flattens visible groups into gap / header / node rows of `key.columns` cards.
///
/// While a search or quick filter is active, groups without matching members are left out.
pub fn build_proxy_list_layout(
    key: ProxyLayoutKey,
    groups: &[(usize, &ProxyGroup)],
    nodes: &BTreeMap<String, ProxyNode>,
    sort_of: &dyn Fn(&str) -> ProxySortMode,
    collapsed: &HashSet<String>,
) -> ProxyListLayout {
    build_proxy_list_layout_with_groups(key, groups, &[], nodes, sort_of, collapsed)
}

/// Flattens visible groups into gap / header / node rows, resolving nested group members against
/// `all_groups` when quick-filter chips are active.
pub fn build_proxy_list_layout_with_groups(
    key: ProxyLayoutKey,
    groups: &[(usize, &ProxyGroup)],
    all_groups: &[ProxyGroup],
    nodes: &BTreeMap<String, ProxyNode>,
    sort_of: &dyn Fn(&str) -> ProxySortMode,
    collapsed: &HashSet<String>,
) -> ProxyListLayout {
    let columns = key.columns.max(1);
    let filter = ProxyMemberFilter {
        query: key.query.clone(),
        reachable_only: key.filter_reachable,
        udp_only: key.filter_udp,
        protocol: key.filter_protocol.clone(),
    };
    let filtering = filter.is_active();
    let mut arranged = Vec::with_capacity(groups.len());
    let mut rows = Vec::new();
    let mut row_offsets_bits = Vec::new();
    let mut group_end_ys_bits = Vec::with_capacity(groups.len());
    let mut cursor_y = 0.0_f32;

    let push_row = |rows: &mut Vec<ProxyListRow>,
                    row_offsets_bits: &mut Vec<u32>,
                    cursor_y: &mut f32,
                    row: ProxyListRow| {
        row_offsets_bits.push(cursor_y.to_bits());
        *cursor_y += row.height();
        rows.push(row);
    };

    for (display_index, (source_index, group)) in groups.iter().enumerate() {
        let filtered = filter_group_members_with_options(&group.all, all_groups, nodes, &filter);
        if filtering && filtered.is_empty() {
            continue;
        }
        let members: Vec<String> = sort_group_members(filtered, nodes, sort_of(&group.name))
            .into_iter()
            .cloned()
            .collect();
        let group_ix = arranged.len();
        if group_ix > 0 {
            push_row(
                &mut rows,
                &mut row_offsets_bits,
                &mut cursor_y,
                ProxyListRow::Gap,
            );
        }
        let expanded = !collapsed.contains(&group.name) && !members.is_empty();
        push_row(
            &mut rows,
            &mut row_offsets_bits,
            &mut cursor_y,
            ProxyListRow::Header {
                group: group_ix,
                last: !expanded,
            },
        );
        if expanded {
            let mut start = 0;
            while start < members.len() {
                let end = (start + columns).min(members.len());
                push_row(
                    &mut rows,
                    &mut row_offsets_bits,
                    &mut cursor_y,
                    ProxyListRow::Nodes {
                        group: group_ix,
                        start,
                        end,
                        last: end == members.len(),
                    },
                );
                start = end;
            }
        }
        group_end_ys_bits.push((group_ix, cursor_y.to_bits()));
        arranged.push(ArrangedGroup {
            source_index: *source_index,
            display_index,
            name: group.name.clone(),
            total: group.all.len(),
            members,
        });
    }
    ProxyListLayout {
        key,
        groups: arranged,
        rows,
        total_height_bits: cursor_y.to_bits(),
        row_offsets_bits,
        group_end_ys_bits,
    }
}

pub(super) fn localized_group_kind(kind: &ProxyGroupKind) -> String {
    match kind {
        ProxyGroupKind::Select => rust_i18n::t!("proxies.kind.select").into_owned(),
        ProxyGroupKind::UrlTest => rust_i18n::t!("proxies.kind.url_test").into_owned(),
        ProxyGroupKind::Fallback => rust_i18n::t!("proxies.kind.fallback").into_owned(),
        ProxyGroupKind::LoadBalance => rust_i18n::t!("proxies.kind.load_balance").into_owned(),
        ProxyGroupKind::Relay => rust_i18n::t!("proxies.kind.relay").into_owned(),
        ProxyGroupKind::Smart => rust_i18n::t!("proxies.kind.smart").into_owned(),
        ProxyGroupKind::Direct => rust_i18n::t!("proxies.kind.direct").into_owned(),
        ProxyGroupKind::Reject => rust_i18n::t!("proxies.kind.reject").into_owned(),
        ProxyGroupKind::Unknown(other) => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use verve_core::kernel::ProxyMode;

    fn sample_nodes() -> BTreeMap<String, ProxyNode> {
        let mut map = BTreeMap::new();
        map.insert(
            "HK-01".into(),
            ProxyNode {
                name: "HK-01".into(),
                protocol: "vless".into(),
                udp: true,
                latest_delay_ms: Some(45),
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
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
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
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
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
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
                delay_state: Default::default(),
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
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
    fn search_preserves_ascii_subsequences_and_unicode_case_folding() {
        let members = vec![
            "HK-Node-98".to_owned(),
            "東京 Étoile".to_owned(),
            "ΟΣ".to_owned(),
        ];
        let nodes = BTreeMap::new();
        for (query, index) in [("hn98", 0), ("Éi", 1), ("東京", 1), ("ος", 2)] {
            assert_eq!(
                filter_group_members(&members, &nodes, query),
                vec![&members[index]]
            );
        }
        assert!(filter_group_members(&members, &nodes, "HNN").is_empty());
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

    fn layout_groups() -> Vec<ProxyGroup> {
        vec![
            ProxyGroup {
                name: "Proxy".into(),
                kind: ProxyGroupKind::Select,
                now: Some("HK-01".into()),
                fixed: None,
                all: vec![
                    "HK-01".into(),
                    "us-west-02".into(),
                    "JP-Tokyo-01".into(),
                    "SG-Untested".into(),
                    "DIRECT".into(),
                ],
                hidden: false,
                test_url: None,
            },
            ProxyGroup {
                name: "Auto".into(),
                kind: ProxyGroupKind::UrlTest,
                now: Some("JP-Tokyo-01".into()),
                fixed: None,
                all: vec!["JP-Tokyo-01".into(), "HK-01".into()],
                hidden: false,
                test_url: None,
            },
        ]
    }

    fn build(
        groups: &[ProxyGroup],
        nodes: &BTreeMap<String, ProxyNode>,
        query: &str,
        sorts: &HashMap<String, ProxySortMode>,
        collapsed: &HashSet<String>,
        columns: usize,
    ) -> ProxyListLayout {
        let indexed: Vec<(usize, &ProxyGroup)> = groups.iter().enumerate().collect();
        let sort_of = |name: &str| sorts.get(name).copied().unwrap_or_default();
        let topology = proxy_topology_fingerprint(&indexed, nodes);
        let key = proxy_layout_key(
            &indexed,
            nodes,
            &BTreeSet::new(),
            topology,
            query,
            &sort_of,
            collapsed,
            columns,
        );
        build_proxy_list_layout(key, &indexed, nodes, &sort_of, collapsed)
    }

    #[test]
    fn layout_flattens_groups_into_header_and_node_rows() {
        let nodes = sample_nodes();
        let groups = layout_groups();
        let layout = build(&groups, &nodes, "", &HashMap::new(), &HashSet::new(), 2);
        let header = |group, last| ProxyListRow::Header { group, last };
        let row = |group, start, end, last| ProxyListRow::Nodes {
            group,
            start,
            end,
            last,
        };
        assert_eq!(
            layout.rows,
            vec![
                header(0, false),
                row(0, 0, 2, false),
                row(0, 2, 4, false),
                row(0, 4, 5, true),
                ProxyListRow::Gap,
                header(1, false),
                row(1, 0, 2, true),
            ]
        );
        assert_eq!(layout.row_of("Proxy", Some("DIRECT")), Some(3));
        assert_eq!(layout.row_of("Auto", None), Some(5));
        let heights = layout.row_heights();
        assert_eq!(heights[0], PROXY_HEADER_ROW_HEIGHT);
        assert_eq!(
            heights[3],
            PROXY_NODE_ROW_HEIGHT + PROXY_CARD_BOTTOM_PADDING
        );

        // Collapsing closes the card at its header; searching hides groups without matches.
        let collapsed: HashSet<String> = ["Proxy".to_owned()].into_iter().collect();
        let layout = build(&groups, &nodes, "", &HashMap::new(), &collapsed, 3);
        assert_eq!(layout.rows[0], header(0, true));
        assert_eq!(layout.row_of("Proxy", Some("HK-01")), Some(0));
        let layout = build(
            &groups,
            &nodes,
            "trojan",
            &HashMap::new(),
            &HashSet::new(),
            3,
        );
        assert_eq!(layout.groups.len(), 1);
        assert_eq!(layout.groups[0].members, ["us-west-02"]);
        assert_eq!(layout.groups[0].total, 5);
    }

    #[test]
    fn delay_updates_keep_the_layout_key_unless_sorted_by_latency() {
        let mut nodes = sample_nodes();
        let groups = layout_groups();
        let before = build(&groups, &nodes, "", &HashMap::new(), &HashSet::new(), 3);
        nodes.get_mut("HK-01").unwrap().latest_delay_ms = Some(999);
        let after = build(&groups, &nodes, "", &HashMap::new(), &HashSet::new(), 3);
        assert_eq!(before.key, after.key, "latency changes only patch badges");

        let sorts: HashMap<String, ProxySortMode> = [("Proxy".to_owned(), ProxySortMode::Latency)]
            .into_iter()
            .collect();
        let sorted = build(&groups, &nodes, "", &sorts, &HashSet::new(), 3);
        nodes.get_mut("HK-01").unwrap().latest_delay_ms = Some(1);
        let resorted = build(&groups, &nodes, "", &sorts, &HashSet::new(), 3);
        assert_ne!(
            sorted.key, resorted.key,
            "latency sort re-arranges on delay change"
        );
        assert_eq!(resorted.groups[0].members[0], "HK-01");

        let mut grown = groups.clone();
        grown[1].all.push("SG-Untested".into());
        let changed = build(&grown, &nodes, "", &HashMap::new(), &HashSet::new(), 3);
        assert_ne!(changed.key.topology, after.key.topology);
        let mut selected = groups.clone();
        selected[0].now = Some("DIRECT".into());
        let reselected = build(&selected, &nodes, "", &HashMap::new(), &HashSet::new(), 3);
        assert_eq!(reselected.key, after.key, "selection is read live");
    }

    #[test]
    fn latency_sorted_group_keeps_its_order_while_members_are_tested() {
        let mut nodes = sample_nodes();
        let groups = layout_groups();
        let indexed: Vec<(usize, &ProxyGroup)> = groups.iter().enumerate().collect();
        let sorts: HashMap<String, ProxySortMode> = [("Proxy".to_owned(), ProxySortMode::Latency)]
            .into_iter()
            .collect();
        let sort_of = |name: &str| sorts.get(name).copied().unwrap_or_default();
        let topology = proxy_topology_fingerprint(&indexed, &nodes);
        let key_with = |nodes: &BTreeMap<String, ProxyNode>, testing: &BTreeSet<String>| {
            proxy_layout_key(
                &indexed,
                nodes,
                testing,
                topology,
                "",
                &sort_of,
                &HashSet::new(),
                3,
            )
        };

        let testing: BTreeSet<String> = ["HK-01".to_owned()].into_iter().collect();
        let started = key_with(&nodes, &testing);
        nodes.get_mut("JP-Tokyo-01").unwrap().latest_delay_ms = Some(1);
        assert_eq!(
            key_with(&nodes, &testing),
            started,
            "results streamed in mid-test do not re-sort the group"
        );
        assert_ne!(
            key_with(&nodes, &BTreeSet::new()),
            started,
            "the group re-sorts once its test finishes"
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
                test_url: None,
            },
            ProxyGroup {
                name: "♻️ 自动选择".into(),
                kind: ProxyGroupKind::UrlTest,
                now: Some("hk-01".into()),
                fixed: None,
                all: vec!["hk-01".into()],
                hidden: false,
                test_url: None,
            },
            ProxyGroup {
                name: "🚀 节点选择".into(),
                kind: ProxyGroupKind::Select,
                now: Some("♻️ 自动选择".into()),
                fixed: None,
                all: vec!["♻️ 自动选择".into(), "hk-01".into()],
                hidden: false,
                test_url: None,
            },
            ProxyGroup {
                name: "GLOBAL".into(),
                kind: ProxyGroupKind::Select,
                now: Some("🚀 节点选择".into()),
                fixed: None,
                all: vec!["🚀 节点选择".into(), "DIRECT".into()],
                hidden: false,
                test_url: None,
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

    fn scroll_spy_groups() -> Vec<ProxyGroup> {
        let make_group = |name: &str, count: usize| ProxyGroup {
            name: name.into(),
            kind: ProxyGroupKind::Select,
            now: Some("N-0".into()),
            fixed: None,
            all: (0..count).map(|i| format!("N-{i}")).collect(),
            hidden: false,
            test_url: None,
        };
        vec![
            make_group("Proxy", 6),     // 2 cols -> 3 rows: 60 + 92 + 92 + 104 = 348
            make_group("Auto", 4),      // 2 cols -> 2 rows: 60 + 92 + 104 = 256
            make_group("Streaming", 2), // 2 cols -> 1 row:  60 + 104 = 164
            make_group("Tail", 1),      // 2 cols -> 1 row:  60 + 104 = 164
        ]
    }

    #[test]
    fn scroll_spy_resolves_top_middle_gaps_collapsed_and_bottom_groups() {
        let nodes = BTreeMap::new();
        let groups = scroll_spy_groups();
        let layout = build(&groups, &nodes, "", &HashMap::new(), &HashSet::new(), 2);

        let proxy_top = layout
            .row_offset_y(layout.row_of("Proxy", None).unwrap())
            .unwrap();
        let auto_top = layout
            .row_offset_y(layout.row_of("Auto", None).unwrap())
            .unwrap();
        let streaming_top = layout
            .row_offset_y(layout.row_of("Streaming", None).unwrap())
            .unwrap();
        let tail_top = layout
            .row_offset_y(layout.row_of("Tail", None).unwrap())
            .unwrap();

        assert_eq!(proxy_top, 0.0);
        assert_eq!(auto_top, 348.0 + PROXY_GAP_ROW_HEIGHT);
        assert_eq!(streaming_top, auto_top + 256.0 + PROXY_GAP_ROW_HEIGHT);
        assert_eq!(tail_top, streaming_top + 164.0 + PROXY_GAP_ROW_HEIGHT);
        assert_eq!(layout.row_offset_y(layout.rows.len()), None);

        let viewport = 420.0;
        let bottom_padding = 108.0;
        let max_scroll = layout.max_scroll_y(viewport, bottom_padding);
        assert!(max_scroll > 0.0);

        // Top of list and mid-first-group resolve to Proxy.
        assert_eq!(
            layout.active_group_at_scroll(0.0, viewport, bottom_padding),
            Some("Proxy")
        );
        assert_eq!(
            layout.active_group_at_scroll(200.0, viewport, bottom_padding),
            Some("Proxy")
        );

        // Crossing into the gap before Auto advances to Auto.
        assert_eq!(
            layout.active_group_at_scroll(
                348.0 - SCROLL_SPY_ANCHOR_OFFSET_PX + 2.0,
                viewport,
                bottom_padding
            ),
            Some("Auto")
        );
        assert_eq!(
            layout.active_group_at_scroll(auto_top, viewport, bottom_padding),
            Some("Auto")
        );

        // Middle of Auto -> Auto; reaching Streaming -> Streaming.
        assert_eq!(
            layout.active_group_at_scroll(auto_top + 120.0, viewport, bottom_padding),
            Some("Auto")
        );
        assert_eq!(
            layout.active_group_at_scroll(streaming_top, viewport, bottom_padding),
            Some("Streaming")
        );

        // Scrolled to bottom resolves to the last group ("Tail") even though Tail is shorter
        // than the viewport and cannot reach the top edge.
        assert!(
            max_scroll < tail_top,
            "Tail should be shorter than viewport so bottom-of-list fallback is exercised"
        );
        assert_eq!(
            layout.active_group_at_scroll(max_scroll, viewport, bottom_padding),
            Some("Tail")
        );
        assert_eq!(
            layout.active_group_at_scroll(max_scroll - 1.0, viewport, bottom_padding),
            Some("Tail")
        );

        // Negative or NaN scroll offsets sanitize cleanly to top.
        assert_eq!(
            layout.active_group_at_scroll(-50.0, viewport, bottom_padding),
            Some("Proxy")
        );
        assert_eq!(
            layout.active_group_at_scroll(f32::NAN, viewport, bottom_padding),
            Some("Proxy")
        );
    }

    #[test]
    fn scroll_spy_handles_collapsed_groups_and_non_scrollable_short_lists() {
        let nodes = BTreeMap::new();
        let groups = scroll_spy_groups();
        let collapsed: HashSet<String> = ["Proxy".into(), "Auto".into()].into_iter().collect();
        let layout = build(&groups, &nodes, "", &HashMap::new(), &collapsed, 2);

        let auto_top = layout
            .row_offset_y(layout.row_of("Auto", None).unwrap())
            .unwrap();
        let streaming_top = layout
            .row_offset_y(layout.row_of("Streaming", None).unwrap())
            .unwrap();
        assert_eq!(auto_top, PROXY_HEADER_ROW_HEIGHT + PROXY_GAP_ROW_HEIGHT);
        assert_eq!(
            streaming_top,
            2.0 * (PROXY_HEADER_ROW_HEIGHT + PROXY_GAP_ROW_HEIGHT)
        );

        // Tall viewport where everything fits (not scrollable): must stay on first group,
        // NOT jump to the last group via bottom-of-list fallback!
        let tall_viewport = 1200.0;
        assert_eq!(layout.max_scroll_y(tall_viewport, 108.0), 0.0);
        assert_eq!(
            layout.active_group_at_scroll(0.0, tall_viewport, 108.0),
            Some("Proxy")
        );

        // Tight viewport where collapsed groups scroll past the top edge one by one.
        let tight_viewport = 220.0;
        assert_eq!(
            layout.active_group_at_scroll(0.0, tight_viewport, 0.0),
            Some("Proxy")
        );
        assert_eq!(
            layout.active_group_at_scroll(auto_top, tight_viewport, 0.0),
            Some("Auto")
        );
        assert_eq!(
            layout.active_group_at_scroll(streaming_top, tight_viewport, 0.0),
            Some("Streaming")
        );

        // Empty layout returns None.
        let empty = ProxyListLayout::default();
        assert_eq!(empty.active_group_at_scroll(0.0, 400.0, 108.0), None);
    }

    #[test]
    fn resolve_delay_test_url_falls_back_to_cloudflare_default() {
        assert_eq!(
            resolve_delay_test_url(""),
            "http://cp.cloudflare.com/generate_204"
        );
        assert_eq!(resolve_delay_test_url("   "), DEFAULT_DELAY_TEST_URL);
        assert_eq!(resolve_delay_test_timeout(0), Duration::from_secs(10));
        assert_eq!(
            resolve_delay_test_url("  https://example.com/204  "),
            "https://example.com/204"
        );
    }

    #[test]
    fn four_state_sorting_quick_filters_top_protocols_and_staleness_work() {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "n-fast".into(),
            ProxyNode {
                name: "n-fast".into(),
                protocol: "VLESS".into(),
                udp: true,
                latest_delay_ms: Some(32),
                delay_state: ProxyDelayState::Measured { delay_ms: 32 },
                delay_tested_at_unix_secs: Some(1_000),
                dialer_proxy: Some("Entry-HK".into()),
                alive: true,
            },
        );
        nodes.insert(
            "n-untested".into(),
            ProxyNode {
                name: "n-untested".into(),
                protocol: "Trojan".into(),
                udp: false,
                latest_delay_ms: None,
                delay_state: ProxyDelayState::Untested,
                delay_tested_at_unix_secs: None,
                dialer_proxy: None,
                alive: true,
            },
        );
        nodes.insert(
            "n-timeout".into(),
            ProxyNode {
                name: "n-timeout".into(),
                protocol: "Shadowsocks".into(),
                udp: true,
                latest_delay_ms: None,
                delay_state: ProxyDelayState::Timeout,
                delay_tested_at_unix_secs: Some(2_000),
                dialer_proxy: None,
                alive: true,
            },
        );
        nodes.insert(
            "n-error".into(),
            ProxyNode {
                name: "n-error".into(),
                protocol: "VLESS".into(),
                udp: false,
                latest_delay_ms: None,
                delay_state: ProxyDelayState::Error,
                delay_tested_at_unix_secs: Some(2_000),
                dialer_proxy: None,
                alive: true,
            },
        );

        let members = vec![
            "n-timeout".to_owned(),
            "n-error".to_owned(),
            "n-untested".to_owned(),
            "n-fast".to_owned(),
        ];
        let sorted: Vec<&str> =
            sort_group_members(members.iter().collect(), &nodes, ProxySortMode::Latency)
                .into_iter()
                .map(String::as_str)
                .collect();
        assert_eq!(sorted, vec!["n-fast", "n-untested", "n-error", "n-timeout"]);

        let by_dialer = filter_group_members(&members, &nodes, "entry-hk");
        assert_eq!(by_dialer, vec![&"n-fast".to_owned()]);

        let reachable_udp = filter_group_members_with_options(
            &members,
            &[],
            &nodes,
            &ProxyMemberFilter {
                query: String::new(),
                reachable_only: true,
                udp_only: true,
                protocol: Some("vless".into()),
            },
        );
        assert_eq!(reachable_udp, vec![&"n-fast".to_owned()]);

        let group = ProxyGroup {
            name: "Proxy".into(),
            kind: ProxyGroupKind::Select,
            now: Some("n-fast".into()),
            fixed: None,
            all: members.clone(),
            hidden: false,
            test_url: None,
        };
        let top = extract_top_protocols(&[(0, &group)], &nodes);
        assert_eq!(top, vec!["VLESS", "Shadowsocks", "Trojan"]);

        let single_proto_group = ProxyGroup {
            name: "Single".into(),
            kind: ProxyGroupKind::Select,
            now: None,
            fixed: None,
            all: vec!["n-fast".into(), "n-error".into()],
            hidden: false,
            test_url: None,
        };
        assert!(extract_top_protocols(&[(0, &single_proto_group)], &nodes).is_empty());

        assert!(!is_delay_stale(
            Some(1_000),
            1_000 + DELAY_STALE_THRESHOLD_SECS
        ));
        assert!(is_delay_stale(
            Some(1_000),
            1_000 + DELAY_STALE_THRESHOLD_SECS + 1
        ));
        assert!(!is_delay_stale(None, 5_000));

        let filter = ProxyMemberFilter {
            reachable_only: true,
            ..Default::default()
        };
        let visible = [(0usize, &group)];
        let testing = BTreeSet::from(["n-untested".to_owned()]);
        let topo = proxy_topology_fingerprint(&visible, &nodes);
        let sort_of = |_: &str| ProxySortMode::Default;
        let collapsed = HashSet::new();
        let key_before = proxy_layout_key_with_filter(
            &visible,
            std::slice::from_ref(&group),
            &nodes,
            &testing,
            topo,
            &filter,
            &sort_of,
            &collapsed,
            2,
        );
        nodes
            .get_mut("n-untested")
            .unwrap()
            .set_delay_state(ProxyDelayState::Measured { delay_ms: 48 }, Some(3_000));
        let key_mid = proxy_layout_key_with_filter(
            &visible,
            std::slice::from_ref(&group),
            &nodes,
            &testing,
            topo,
            &filter,
            &sort_of,
            &collapsed,
            2,
        );
        assert_eq!(key_before, key_mid);
        let key_after = proxy_layout_key_with_filter(
            &visible,
            std::slice::from_ref(&group),
            &nodes,
            &BTreeSet::new(),
            topo,
            &filter,
            &sort_of,
            &collapsed,
            2,
        );
        assert_ne!(key_mid, key_after);
    }
}
