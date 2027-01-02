//! Proxies feature slice: Editorial Sanctuary top strip with centered `ModeButtonGroup`,
//! horizontal scrollable group selector `Chip` strip, toggleable pill search input,
//! borderless tonal proxy groups with fluid multi-column virtualized node tiles,
//! contextual bottom `FloatingActionDock`, and floating external proxy providers `SideSheet`.

mod group_card;
mod group_details;
pub mod model;
pub mod providers_sheet;
#[cfg(test)]
mod scroll_tests;

pub use model::{
    ArrangedGroup, DELAY_STALE_THRESHOLD_SECS, GLOBAL_PROXY_GROUP, GlobalModeSafetyIssue,
    MAX_PROTOCOL_FILTER_CHIPS, ProxyLayoutKey, ProxyListLayout, ProxyListRow, ProxyMemberFilter,
    ProxySortMode, build_proxy_list_layout, build_proxy_list_layout_with_groups,
    compute_grid_columns, extract_top_protocols, filter_group_members,
    filter_group_members_with_options, format_delay_age, global_mode_safety_issue,
    is_builtin_proxy, is_delay_stale, is_group_clickable, is_group_fixed, is_group_pinnable,
    is_group_selectable, proxy_layout_key, proxy_layout_key_with_filter,
    proxy_topology_fingerprint, resolve_group_leaf, select_primary_selector_group,
    sort_group_members, visible_groups_for_mode,
};
pub use providers_sheet::ProxyProvidersSheet;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext, Context, ElementId, Entity, FocusHandle, Global,
    InteractiveElement, IntoElement, KeyBinding, ParentElement, Pixels, Render, ScrollDelta,
    ScrollHandle, ScrollStrategy, SharedString, Size, StatefulInteractiveElement, Styled,
    Subscription, TouchPhase, Window, canvas, div, linear_color_stop, linear_gradient, point,
    prelude::FluentBuilder, px, size,
};
use gpui_base::{Collapsible as BaseCollapsible, VirtualListScrollHandle, v_virtual_list};
use gpui_material::foundation::{animate_with_status, current_material_theme};
use gpui_material::theme::{CornerShape, MotionKind, MotionSpec, MotionSpeed};
use gpui_material::{
    Badge, Banner, BannerColors, Button, Chip, ChipColors, ChipStateColors, ControlShapes,
    ControlSize, IconButton, Scrollbar, SearchBar, SearchStyle, SemanticTone, Text, TextFieldEvent,
    TextFieldState, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::kernel::{ProxyGroup, ProxyMode};
use verve_core::{DomainKind, Revision};
use verve_ui_kit::{
    DockDivider, EmptyCanvas, FloatingActionDock, ModeButtonGroup, ModeOption, PageCanvas,
    ThemeTokens, TonalPill, TonalPillTone, ToolbarExitDirection, ToolbarScrollBehavior,
    ToolbarScrollState, theme_tokens,
};

use crate::bridge::proxy_groups::{
    find_global_proxy_group, visible_indexed_groups_for_mode_with_hidden,
};
use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::i18n::{AppLocale, current_locale};
use crate::shell::nav::symbol_icon;
use crate::shell::{ShellHandle, SideSheetSpec};

use group_card::{ProbeSettings, RowMotion};
use model::{resolve_delay_test_timeout, resolve_delay_test_url};

/// Key context attached to the root [`ProxiesView`] container for scoped shortcuts (`Ctrl/Cmd+F`).
pub const PROXIES_KEY_CONTEXT: &str = "VerveProxies";

const PROXIES_SEARCH_PREDICATE: &str = "VerveProxies && !HotkeyRecorder";

fn tonal_filter_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    tokens: &ThemeTokens,
) -> Chip {
    Chip::filter(id, label)
        .tonal(true)
        .selected(selected)
        .shapes(ControlShapes {
            resting: Some(CornerShape::Full),
            pressed: Some(CornerShape::Radii([12.0; 4])),
            checked: Some(CornerShape::Radii([14.0; 4])),
        })
        .colors(ChipColors {
            enabled: ChipStateColors {
                container: Some(tokens.surface_container_low),
                label: Some(tokens.on_surface),
                leading: Some(tokens.on_surface_variant),
                trailing: Some(tokens.on_surface_variant),
                ..Default::default()
            },
            selected: ChipStateColors {
                container: Some(tokens.secondary_container),
                label: Some(tokens.on_secondary_container),
                leading: Some(tokens.on_secondary_container),
                trailing: Some(tokens.on_secondary_container),
                ..Default::default()
            },
            ..Default::default()
        })
}

gpui::actions!(
    verve_proxies,
    [
        /// Opens and focuses the Proxies inline search & quick-filter bar (`Ctrl+F` / `Cmd+F`).
        OpenProxiesSearch,
    ]
);

struct ProxiesShortcutsBound;
impl Global for ProxiesShortcutsBound {}

fn bind_proxies_shortcuts(cx: &mut App) {
    if cx.has_global::<ProxiesShortcutsBound>() {
        return;
    }
    cx.set_global(ProxiesShortcutsBound);

    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut bindings = vec![KeyBinding::new(
        "ctrl-f",
        OpenProxiesSearch,
        Some(PROXIES_SEARCH_PREDICATE),
    )];

    #[cfg(target_os = "macos")]
    bindings.push(KeyBinding::new(
        "cmd-f",
        OpenProxiesSearch,
        Some(PROXIES_SEARCH_PREDICATE),
    ));

    cx.bind_keys(bindings);
}

const PROVIDERS_SHEET_WIDTH_PX: f32 = 460.0;
const FLOATING_DOCK_CLEARANCE_PX: f32 = 108.0;
const SCROLL_SPY_UNLOCK_DELTA_PX: f32 = 1.0;
const GROUP_STRIP_SCROLL_EPSILON_PX: f32 = 1.0;
const GROUP_STRIP_STEP_MIN_PX: f32 = 160.0;
const GROUP_STRIP_STEP_MAX_PX: f32 = 320.0;
const GROUP_STRIP_STEP_DEFAULT_PX: f32 = 220.0;
const GROUP_STRIP_STEP_VIEWPORT_RATIO: f32 = 0.65;
const GROUP_STRIP_FADE_WIDTH_PX: f32 = 28.0;
const GROUP_STRIP_ANIM_SCALE_PX: f32 = 200.0;
const DOCK_SCROLL_SETTLE_DELTA_PX: f32 = 40.0;
/// Hard upper bound on concurrent GPUI animation slots used by proxy node tiles across all
/// groups, preventing unbounded animation-table growth on subscriptions with thousands of nodes.
pub(super) const MAX_ANIMATED_NODE_SLOTS: usize = 16;

/// Bounded ring-buffer mapping recently selected/highlighted `(group, member)` pairs to a small
/// fixed pool of GPUI animation slot indices (`0..MAX_ANIMATED_NODE_SLOTS`).
#[derive(Default)]
pub(super) struct BoundedNodeAnimSlots {
    entries: Vec<String>,
    cursor: usize,
}

impl BoundedNodeAnimSlots {
    /// Looks up an existing slot for `(group, member)` or allocates one when `should_track` is
    /// `true`. Unselected, unhighlighted nodes outside the ring return `None` so they register
    /// zero GPUI animation entries.
    pub(super) fn slot_for(
        &mut self,
        group: &str,
        member: &str,
        should_track: bool,
    ) -> Option<usize> {
        if let Some(ix) = self.entries.iter().position(|entry| {
            entry
                .split_once('\0')
                .is_some_and(|(g, m)| g == group && m == member)
        }) {
            return Some(ix);
        }
        if !should_track {
            return None;
        }
        let mut key = String::with_capacity(group.len() + 1 + member.len());
        key.push_str(group);
        key.push('\0');
        key.push_str(member);
        if self.entries.len() < MAX_ANIMATED_NODE_SLOTS {
            let ix = self.entries.len();
            self.entries.push(key);
            Some(ix)
        } else {
            let ix = self.cursor % MAX_ANIMATED_NODE_SLOTS;
            self.entries[ix] = key;
            self.cursor = (ix + 1) % MAX_ANIMATED_NODE_SLOTS;
            Some(ix)
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod anim_slot_tests {
    use super::*;

    #[test]
    fn bounded_node_anim_slots_caps_animation_keys_across_thousands_of_nodes() {
        let mut slots = BoundedNodeAnimSlots::default();
        // Unselected/unhighlighted nodes never allocate animation keys.
        for i in 0..2_000 {
            assert_eq!(slots.slot_for("Proxy", &format!("node-{i}"), false), None);
        }
        assert_eq!(slots.len(), 0);

        // Even after tracking 1,000 distinct selections, slots remain strictly bounded.
        for i in 0..1_000 {
            let slot = slots.slot_for("Proxy", &format!("node-{i}"), true);
            assert!(slot.is_some_and(|s| s < MAX_ANIMATED_NODE_SLOTS));
        }
        assert_eq!(slots.len(), MAX_ANIMATED_NODE_SLOTS);
    }
}

/// Active spring scroll state for the horizontal group chip strip when stepped via chevrons.
#[derive(Debug, Clone, Copy)]
struct GroupStripScrollAnim {
    start_x: f32,
    target_x: f32,
    seeded: bool,
}

/// Suppresses scroll-spy overwrites after a programmatic jump (`focus_group` or
/// `locate_selected_node`) until the jump settles and the user scrolls again.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ScrollSpyLock {
    /// Scroll-spy tracks the visible group freely.
    Unlocked,
    /// A programmatic scroll was just requested; wait for `VirtualList::prepaint` to settle.
    PendingReveal,
    /// Programmatic scroll settled at this positive scroll-top offset; stay locked until moved.
    LockedAt(f32),
}

/// Horizontal overflow affordance state for the top group chip strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct GroupStripOverflow {
    can_scroll_left: bool,
    can_scroll_right: bool,
}

fn strip_scroll_affordance(handle: &ScrollHandle) -> GroupStripOverflow {
    let max_x = f32::from(handle.max_offset().x);
    if !max_x.is_finite() || max_x <= GROUP_STRIP_SCROLL_EPSILON_PX {
        return GroupStripOverflow::default();
    }
    let scroll_x = (-f32::from(handle.offset().x)).clamp(0.0, max_x);
    GroupStripOverflow {
        can_scroll_left: scroll_x > GROUP_STRIP_SCROLL_EPSILON_PX,
        can_scroll_right: scroll_x < max_x - GROUP_STRIP_SCROLL_EPSILON_PX,
    }
}

fn group_strip_scroll_label(left: bool) -> &'static str {
    match (current_locale(), left) {
        (AppLocale::ZhCn, true) => "向左滚动分组",
        (AppLocale::ZhCn, false) => "向右滚动分组",
        (AppLocale::EnUs, true) => "Scroll groups left",
        (AppLocale::EnUs, false) => "Scroll groups right",
    }
}

/// Vertical feature view for inspecting proxy groups, searching/sorting nodes,
/// switching outbound selectors, and running single/group/all latency probes.
pub struct ProxiesView {
    store: Entity<UiStore>,
    pub(super) commands: CommandDispatcher,
    shell: ShellHandle,
    focus_handle: FocusHandle,
    list_scroll: VirtualListScrollHandle,
    dock_scroll_state: Entity<ToolbarScrollState>,
    last_dock_scroll_top: Rc<Cell<f32>>,
    group_strip_scroll: ScrollHandle,
    group_strip_overflow: Rc<Cell<GroupStripOverflow>>,
    group_strip_anim: Option<GroupStripScrollAnim>,
    group_strip_animating: Rc<Cell<bool>>,
    scroll_spy_lock: Rc<Cell<ScrollSpyLock>>,
    last_scrolled_chip_group: Option<String>,
    layout: Rc<ProxyListLayout>,
    row_sizes: Rc<Vec<Size<Pixels>>>,
    layout_builds: usize,
    topology_cache: Option<(Revision, ProxyMode, bool, u64)>,
    protocol_chips: Option<Vec<String>>,
    pending_reveal: Option<(String, Option<String>)>,
    search_state: Option<Entity<TextFieldState>>,
    _search_sub: Option<Subscription>,
    search_query: String,
    search_open: bool,
    filter_reachable: bool,
    filter_udp: bool,
    filter_protocol: Option<String>,
    show_hidden_groups: bool,
    active_group: Option<String>,
    collapsed_groups: HashSet<String>,
    group_sort_modes: HashMap<String, ProxySortMode>,
    highlighted_target: Option<(String, String)>,
    highlighted_group: Option<String>,
    pub(super) node_anim_slots: RefCell<BoundedNodeAnimSlots>,
    _store_sub: Subscription,
}

impl ProxiesView {
    /// Creates a new [`ProxiesView`] subscribed to `Runtime`, `Proxies`, and `Settings` domains.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        bind_proxies_shortcuts(cx);
        let store_sub = cx.subscribe(&store, |_, _, ev: &DomainChanged, cx| {
            if matches!(
                ev.0,
                DomainKind::Runtime | DomainKind::Proxies | DomainKind::Settings
            ) {
                cx.notify();
            }
        });
        let dock_scroll_state = cx.new(|_| ToolbarScrollState::new());
        let focus_handle = cx.focus_handle();
        Self {
            store,
            commands,
            shell,
            focus_handle,
            list_scroll: VirtualListScrollHandle::new(),
            dock_scroll_state,
            last_dock_scroll_top: Rc::new(Cell::new(0.0)),
            group_strip_scroll: ScrollHandle::new(),
            group_strip_overflow: Rc::new(Cell::new(GroupStripOverflow::default())),
            group_strip_anim: None,
            group_strip_animating: Rc::new(Cell::new(false)),
            scroll_spy_lock: Rc::new(Cell::new(ScrollSpyLock::Unlocked)),
            last_scrolled_chip_group: None,
            layout: Rc::default(),
            row_sizes: Rc::default(),
            layout_builds: 0,
            topology_cache: None,
            protocol_chips: None,
            pending_reveal: None,
            search_state: None,
            _search_sub: None,
            search_query: String::new(),
            search_open: false,
            filter_reachable: false,
            filter_udp: false,
            filter_protocol: None,
            show_hidden_groups: false,
            active_group: None,
            collapsed_groups: HashSet::new(),
            group_sort_modes: HashMap::new(),
            highlighted_target: None,
            highlighted_group: None,
            node_anim_slots: RefCell::new(BoundedNodeAnimSlots::default()),
            _store_sub: store_sub,
        }
    }

    /// Returns the view's root [`FocusHandle`] (used for scoped `Ctrl/Cmd+F` search focus).
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Opens the scoped [`ProxyProvidersSheet`] in the shell's right-hand side sheet host
    /// and refreshes external proxy providers if the kernel is running.
    pub fn open_providers_sheet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ProxyProvidersSheet> {
        let store = self.store.clone();
        let commands = self.commands.clone();
        let title = rust_i18n::t!("proxies.providers.title").into_owned();
        let sheet = cx.new(|cx| ProxyProvidersSheet::new(store, commands, cx));
        self.shell.open_sheet(
            SideSheetSpec::new(title, sheet.clone().into()).width(px(PROVIDERS_SHEET_WIDTH_PX)),
            window,
            cx,
        );
        if self.store.read(cx).runtime().kernel_running {
            self.commands.refresh_proxy_providers();
        }
        sheet
    }

    /// Returns `true` when the named proxy group is currently collapsed.
    pub fn is_group_collapsed(&self, group_name: &str) -> bool {
        self.collapsed_groups.contains(group_name)
    }

    /// Toggles the collapsed/expanded state of `group_name`.
    pub fn toggle_group_collapsed(
        &mut self,
        group_name: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let name = group_name.into();
        if !self.collapsed_groups.remove(&name) {
            self.collapsed_groups.insert(name);
        }
        cx.notify();
    }

    /// Returns the active [`ProxySortMode`] for `group_name`.
    pub fn group_sort_mode(&self, group_name: &str) -> ProxySortMode {
        self.group_sort_modes
            .get(group_name)
            .copied()
            .unwrap_or_default()
    }

    /// Sets the [`ProxySortMode`] for `group_name`.
    pub fn set_group_sort_mode(
        &mut self,
        group_name: impl Into<String>,
        mode: ProxySortMode,
        cx: &mut Context<Self>,
    ) {
        self.group_sort_modes.insert(group_name.into(), mode);
        cx.notify();
    }

    /// Cycles the [`ProxySortMode`] for `group_name`.
    pub fn cycle_group_sort_mode(&mut self, group_name: impl Into<String>, cx: &mut Context<Self>) {
        let name = group_name.into();
        let next = self.group_sort_mode(&name).next();
        self.group_sort_modes.insert(name, next);
        cx.notify();
    }

    /// Applies `mode` across all currently visible proxy groups (invoked by the floating dock).
    pub fn set_all_visible_sort_mode(&mut self, mode: ProxySortMode, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let proxy_mode = store.runtime().proxy_mode;
        let names: Vec<String> = visible_groups_for_mode(&store.proxies().groups, proxy_mode)
            .into_iter()
            .map(|g| g.name.clone())
            .collect();
        for name in names {
            self.group_sort_modes.insert(name, mode);
        }
        cx.notify();
    }

    /// Returns the combined search query and quick-filter chip criteria currently active.
    pub fn active_filter(&self) -> ProxyMemberFilter {
        ProxyMemberFilter {
            query: self.search_query.clone(),
            reachable_only: self.filter_reachable,
            udp_only: self.filter_udp,
            protocol: self.filter_protocol.clone(),
        }
    }

    /// Returns `true` when any text query or quick-filter chip is active.
    pub fn has_active_filters(&self) -> bool {
        self.active_filter().is_active()
    }

    /// Returns `true` when the pill search bar is currently expanded or has an active query/filter.
    pub fn is_search_open(&self) -> bool {
        self.search_open || self.has_active_filters()
    }

    /// Opens the inline search & quick-filter bar and focuses the search input (`Ctrl/Cmd+F`).
    pub fn open_and_focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = true;
        let state = self.ensure_search_state(window, cx);
        state.update(cx, |editor, cx| {
            editor.focus(window, cx);
        });
        cx.notify();
    }

    /// Toggles visibility of the pill search bar, clearing any active query and filter chips when closed.
    pub fn toggle_search_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_search_open() {
            self.search_open = false;
            if self.has_active_filters() {
                self.clear_all_filters(window, cx);
            } else {
                cx.notify();
            }
        } else {
            self.open_and_focus_search(window, cx);
        }
    }

    /// Returns `true` when the `Reachable` quick-filter chip is enabled.
    pub const fn filter_reachable(&self) -> bool {
        self.filter_reachable
    }

    /// Enables or disables the `Reachable` quick-filter chip.
    pub fn set_filter_reachable(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.filter_reachable != enabled {
            self.filter_reachable = enabled;
            if enabled {
                self.search_open = true;
            }
            self.highlighted_target = None;
            self.highlighted_group = None;
            self.scroll_spy_lock.set(ScrollSpyLock::Unlocked);
            cx.notify();
        }
    }

    /// Toggles the `Reachable` quick-filter chip.
    pub fn toggle_filter_reachable(&mut self, cx: &mut Context<Self>) {
        self.set_filter_reachable(!self.filter_reachable, cx);
    }

    /// Returns `true` when the `UDP` quick-filter chip is enabled.
    pub const fn filter_udp(&self) -> bool {
        self.filter_udp
    }

    /// Enables or disables the `UDP` quick-filter chip.
    pub fn set_filter_udp(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.filter_udp != enabled {
            self.filter_udp = enabled;
            if enabled {
                self.search_open = true;
            }
            self.highlighted_target = None;
            self.highlighted_group = None;
            self.scroll_spy_lock.set(ScrollSpyLock::Unlocked);
            cx.notify();
        }
    }

    /// Toggles the `UDP` quick-filter chip.
    pub fn toggle_filter_udp(&mut self, cx: &mut Context<Self>) {
        self.set_filter_udp(!self.filter_udp, cx);
    }

    /// Returns the currently selected protocol quick-filter chip, if any.
    pub fn filter_protocol(&self) -> Option<&str> {
        self.filter_protocol.as_deref()
    }

    /// Sets or clears the single-select protocol quick-filter chip.
    pub fn set_filter_protocol(&mut self, protocol: Option<String>, cx: &mut Context<Self>) {
        let normalized = protocol
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty());
        if self.filter_protocol != normalized {
            self.filter_protocol = normalized;
            if self.filter_protocol.is_some() {
                self.search_open = true;
            }
            self.highlighted_target = None;
            self.highlighted_group = None;
            self.scroll_spy_lock.set(ScrollSpyLock::Unlocked);
            cx.notify();
        }
    }

    /// Toggles a single-select protocol quick-filter chip (clicking the active protocol clears it).
    pub fn toggle_filter_protocol(&mut self, protocol: &str, cx: &mut Context<Self>) {
        let same = self
            .filter_protocol
            .as_deref()
            .is_some_and(|cur| cur.eq_ignore_ascii_case(protocol.trim()));
        if same {
            self.set_filter_protocol(None, cx);
        } else {
            self.set_filter_protocol(Some(protocol.to_owned()), cx);
        }
    }

    /// Clears the text search query and all quick-filter chips.
    pub fn clear_all_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_reachable = false;
        self.filter_udp = false;
        self.filter_protocol = None;
        self.set_search_query(String::new(), window, cx);
    }

    /// Returns the current global search query string.
    pub fn search_query(&self) -> &str {
        &self.search_query
    }

    /// Updates the global search query and synchronizes the retained [`TextFieldState`].
    pub fn set_search_query(
        &mut self,
        query: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = query.into();
        self.search_query = next.clone();
        if !next.is_empty() {
            self.search_open = true;
        }
        self.highlighted_target = None;
        self.highlighted_group = None;
        self.scroll_spy_lock.set(ScrollSpyLock::Unlocked);
        let state = self.ensure_search_state(window, cx);
        state.update(cx, |editor, cx| {
            editor.set_value(next, window, cx);
        });
        cx.notify();
    }

    /// Clears the global search filter and resets the search input field.
    pub fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_search_query(String::new(), window, cx);
    }

    /// Returns the `(group_name, node_name)` currently highlighted by a locate action, if any.
    pub fn highlighted_target(&self) -> Option<(&str, &str)> {
        self.highlighted_target
            .as_ref()
            .map(|(g, n)| (g.as_str(), n.as_str()))
    }

    /// Returns the proxy group name currently highlighted by a rule-jump or chip-select focus action.
    pub fn highlighted_group(&self) -> Option<&str> {
        self.highlighted_group.as_deref()
    }

    /// Returns the proxy group name currently active in the top group chip strip (synchronized via
    /// scroll-spy and explicit group jumps).
    pub fn active_group(&self) -> Option<&str> {
        self.active_group.as_deref()
    }

    pub(super) fn clear_highlight(&mut self, cx: &mut Context<Self>) {
        let cleared_target = self.highlighted_target.take().is_some();
        let cleared_group = self.highlighted_group.take().is_some();
        if cleared_target || cleared_group {
            cx.notify();
        }
    }

    /// Returns `true` when hidden proxy groups (`hidden: true`) are currently shown.
    pub fn show_hidden_groups(&self) -> bool {
        self.show_hidden_groups
    }

    /// Toggles visibility of proxy groups marked `hidden: true`.
    pub fn toggle_show_hidden_groups(&mut self, cx: &mut Context<Self>) {
        self.show_hidden_groups = !self.show_hidden_groups;
        self.topology_cache = None;
        self.scroll_spy_lock.set(ScrollSpyLock::Unlocked);
        cx.notify();
    }

    /// Expands `group_name`, clears any search filter hiding it, reveals hidden groups if needed,
    /// highlights its card, and schedules scrolling to its header row.
    ///
    /// Returns `true` if `group_name` is visible under the active [`ProxyMode`] (revealing
    /// `hidden: true` groups automatically), or `false` if it does not exist or is filtered out
    /// by the current proxy mode (e.g., `Direct` mode or a non-`GLOBAL` group under `Global`).
    pub fn focus_group(
        &mut self,
        group_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (mode, target_exists, target_hidden, visible_when_hidden_shown) = {
            let store = self.store.read(cx);
            let mode = store.runtime().proxy_mode;
            let groups = &store.proxies().groups;
            let target = groups.iter().find(|g| g.name == group_name);
            let exists = target.is_some();
            let hidden = target.is_some_and(|g| g.hidden);
            let visible = visible_indexed_groups_for_mode_with_hidden(groups, mode, true)
                .into_iter()
                .any(|(_, g)| g.name == group_name);
            (mode, exists, hidden, visible)
        };
        if !target_exists {
            return false;
        }
        if !visible_when_hidden_shown {
            self.commands.notify_info(
                rust_i18n::t!(
                    "proxies.group_hidden_by_mode_toast",
                    group = group_name,
                    mode = match mode {
                        ProxyMode::Rule => rust_i18n::t!("mode.rule").into_owned(),
                        ProxyMode::Global => rust_i18n::t!("mode.global").into_owned(),
                        ProxyMode::Direct => rust_i18n::t!("mode.direct").into_owned(),
                    }
                )
                .into_owned(),
            );
            return false;
        }
        if target_hidden && !self.show_hidden_groups {
            self.show_hidden_groups = true;
            self.topology_cache = None;
        }

        self.collapsed_groups.remove(group_name);
        if self.has_active_filters() {
            let filter = self.active_filter();
            let group_has_match = {
                let store = self.store.read(cx);
                let proxies = store.proxies();
                proxies
                    .groups
                    .iter()
                    .find(|g| g.name == group_name)
                    .is_some_and(|group| {
                        !filter_group_members_with_options(
                            &group.all,
                            &proxies.groups,
                            &proxies.nodes,
                            &filter,
                        )
                        .is_empty()
                    })
            };
            // Preserve active search/filter chips whenever the target group already has matching
            // nodes (such as clicking any chip in the filtered top group strip); only clear
            // filters when jumping from outside (e.g. Rules page) to an otherwise hidden group.
            if !group_has_match {
                self.filter_reachable = false;
                self.filter_udp = false;
                self.filter_protocol = None;
                if !self.search_query.trim().is_empty() {
                    self.search_query.clear();
                    if let Some(state) = &self.search_state {
                        state.update(cx, |editor, cx| {
                            editor.set_value(String::new(), window, cx);
                        });
                    }
                }
            }
        }

        self.active_group = Some(group_name.to_owned());
        self.scroll_spy_lock.set(ScrollSpyLock::PendingReveal);
        self.last_scrolled_chip_group = None;
        self.highlighted_target = None;
        self.highlighted_group = Some(group_name.to_owned());
        self.pending_reveal = Some((group_name.to_owned(), None));
        cx.notify();
        true
    }

    /// Expands `group_name`, clears any search filter hiding its active node, highlights the
    /// selected node card, and emits a confirmation toast.
    pub fn locate_selected_node(
        &mut self,
        group_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let proxies = self.store.read(cx).proxies().clone();
        let group = proxies.groups.iter().find(|g| g.name == group_name)?;
        let selected = group.now.clone()?;

        self.collapsed_groups.remove(group_name);

        if self.has_active_filters() {
            let single = [selected.clone()];
            let filter = self.active_filter();
            let visible = filter_group_members_with_options(
                &single,
                &proxies.groups,
                &proxies.nodes,
                &filter,
            );
            if visible.is_empty() {
                self.filter_reachable = false;
                self.filter_udp = false;
                self.filter_protocol = None;
                if !self.search_query.trim().is_empty() {
                    self.search_query.clear();
                    if let Some(state) = &self.search_state {
                        state.update(cx, |editor, cx| {
                            editor.set_value(String::new(), window, cx);
                        });
                    }
                }
            }
        }

        self.active_group = Some(group_name.to_owned());
        self.scroll_spy_lock.set(ScrollSpyLock::PendingReveal);
        self.last_scrolled_chip_group = None;
        self.highlighted_target = Some((group_name.to_owned(), selected.clone()));
        self.highlighted_group = None;
        self.pending_reveal = Some((group_name.to_owned(), Some(selected.clone())));
        self.commands.notify_info(
            rust_i18n::t!(
                "proxies.located_toast",
                group = group_name,
                node = selected.as_str()
            )
            .into_owned(),
        );
        cx.notify();
        Some(selected)
    }

    /// Cached flattened rows of the list as of the last render.
    pub fn list_layout(&self) -> &ProxyListLayout {
        &self.layout
    }

    /// Number of times the row layout was rebuilt (latency-only updates do not rebuild it).
    pub fn layout_build_count(&self) -> usize {
        self.layout_builds
    }

    /// Returns the current scroll-driven collapsed fraction (`0.0` expanded .. `1.0` hidden) of
    /// the bottom [`FloatingActionDock`].
    pub fn dock_collapsed_fraction(&self, cx: &gpui::App) -> f32 {
        self.dock_scroll_state.read(cx).collapsed_fraction()
    }

    /// Rebuilds the cached rows when their inputs changed and applies any pending scroll.
    fn sync_layout(
        &mut self,
        proxies: &verve_core::ProxiesSlice,
        mode: ProxyMode,
        visible: &[(usize, &ProxyGroup)],
        columns: usize,
    ) {
        let (topology, previous) = match self.topology_cache {
            Some((revision, cached_mode, cached_show_hidden, fingerprint))
                if revision == proxies.revision
                    && cached_mode == mode
                    && cached_show_hidden == self.show_hidden_groups =>
            {
                (fingerprint, Some(&self.layout.key))
            }
            _ => {
                let fingerprint = proxy_topology_fingerprint(visible, &proxies.nodes);
                if fingerprint != self.layout.key.topology {
                    self.protocol_chips = None;
                }
                self.topology_cache =
                    Some((proxies.revision, mode, self.show_hidden_groups, fingerprint));
                (fingerprint, None)
            }
        };
        let sorts = &self.group_sort_modes;
        let sort_of = |name: &str| sorts.get(name).copied().unwrap_or_default();
        let filter = self.active_filter();
        let key = model::layout_key_reusing_delays(
            visible,
            &proxies.groups,
            &proxies.nodes,
            &proxies.delay_testing,
            topology,
            &filter,
            &sort_of,
            &self.collapsed_groups,
            columns,
            previous,
        );
        let mut rebuilt = false;
        if key != self.layout.key || self.row_sizes.len() != self.layout.rows.len() {
            let layout = build_proxy_list_layout_with_groups(
                key,
                visible,
                &proxies.groups,
                &proxies.nodes,
                &sort_of,
                &self.collapsed_groups,
            );
            self.row_sizes = Rc::new(
                layout
                    .row_heights()
                    .into_iter()
                    .map(|h| size(px(0.0), px(h)))
                    .collect(),
            );
            self.layout = Rc::new(layout);
            self.layout_builds += 1;
            rebuilt = true;
        }
        if let Some((group, member)) = self.pending_reveal.take() {
            if let Some(ix) = self.layout.row_of(&group, member.as_deref()) {
                if member.is_some() {
                    self.list_scroll.scroll_to_item(ix, ScrollStrategy::Center);
                } else if let Some(offset_y) = self.layout.row_offset_y(ix) {
                    // Align the jumped group's header flush with the top of the viewport so
                    // clicking a group chip stays aligned with top-edge scroll-spy.
                    self.list_scroll.set_offset(point(px(0.0), px(-offset_y)));
                } else {
                    self.list_scroll.scroll_to_item(ix, ScrollStrategy::Top);
                }
            }
        } else if rebuilt && matches!(self.scroll_spy_lock.get(), ScrollSpyLock::LockedAt(_)) {
            self.scroll_spy_lock.set(ScrollSpyLock::Unlocked);
        }
    }

    /// Synchronizes `self.active_group` with the virtualized list's current scroll position unless
    /// locked by an in-flight/settled programmatic jump. Returns `true` when `active_group` changed.
    fn sync_scroll_spy(&mut self) -> bool {
        if self.layout.groups.is_empty() {
            return false;
        }

        let raw_y = f32::from(self.list_scroll.offset().y);
        let viewport_h = f32::from(self.list_scroll.bounds().size.height);
        let clamped_top =
            self.layout
                .clamped_scroll_top(raw_y, viewport_h, FLOATING_DOCK_CLEARANCE_PX);

        let active_in_layout = self
            .active_group
            .as_deref()
            .is_some_and(|name| self.layout.groups.iter().any(|g| g.name == name));

        match self.scroll_spy_lock.get() {
            ScrollSpyLock::PendingReveal if active_in_layout => return false,
            ScrollSpyLock::LockedAt(locked_top)
                if active_in_layout
                    && (clamped_top - locked_top).abs() <= SCROLL_SPY_UNLOCK_DELTA_PX =>
            {
                return false;
            }
            ScrollSpyLock::PendingReveal | ScrollSpyLock::LockedAt(_) => {
                self.scroll_spy_lock.set(ScrollSpyLock::Unlocked);
            }
            ScrollSpyLock::Unlocked => {}
        }

        let Some(resolved) =
            self.layout
                .active_group_at_scroll(clamped_top, viewport_h, FLOATING_DOCK_CLEARANCE_PX)
        else {
            return false;
        };

        if self.active_group.as_deref() != Some(resolved) {
            self.active_group = Some(resolved.to_owned());
            return true;
        }
        false
    }

    /// Feeds the current virtual list scroll offset into `dock_scroll_state` so scrolling down
    /// hides the bottom `FloatingActionDock` and scrolling up springs it back.
    fn sync_dock_scroll(&mut self, cx: &mut Context<Self>) {
        let raw_y = f32::from(self.list_scroll.offset().y);
        let viewport_h = f32::from(self.list_scroll.bounds().size.height);
        let clamped_top = if self.layout.groups.is_empty() {
            0.0
        } else {
            self.layout
                .clamped_scroll_top(raw_y, viewport_h, FLOATING_DOCK_CLEARANCE_PX)
        };
        let prev = self.last_dock_scroll_top.get();
        if (clamped_top - prev).abs() > 0.5 {
            self.last_dock_scroll_top.set(clamped_top);
            let delta = clamped_top - prev;
            self.dock_scroll_state.update(cx, |state, cx| {
                state.set_content_offset(px(clamped_top), cx);
                if delta.abs() >= DOCK_SCROLL_SETTLE_DELTA_PX || clamped_top <= 0.5 {
                    state.settle(0.0, cx);
                }
            });
        }
    }

    fn cancel_group_strip_animation(&mut self) {
        self.group_strip_anim = None;
        self.group_strip_animating.set(false);
    }

    /// Advances any active chevron-triggered horizontal scroll spring on `group_strip_scroll`,
    /// snapping immediately under `reduce_motion` and settling cleanly to `0fps` idle.
    fn sync_group_strip_animation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut anim) = self.group_strip_anim else {
            self.group_strip_animating.set(false);
            return;
        };
        let max_x = f32::from(self.group_strip_scroll.max_offset().x);
        if !max_x.is_finite() || max_x <= GROUP_STRIP_SCROLL_EPSILON_PX {
            self.cancel_group_strip_animation();
            return;
        }
        let target_x = anim.target_x.clamp(-max_x, 0.0);
        if cx.reduce_motion() || !window.is_visible() {
            self.group_strip_scroll
                .set_offset(point(px(target_x), px(0.0)));
            self.cancel_group_strip_animation();
            return;
        }
        if !anim.seeded {
            animate_with_status(
                "proxies-group-strip-scroll-x",
                anim.start_x.clamp(-max_x, 0.0) / GROUP_STRIP_ANIM_SCALE_PX,
                MotionSpec::Instant,
                window,
                cx,
            );
            anim.seeded = true;
        }
        let spec = current_material_theme(window, cx).motion.spec(
            MotionKind::Effects,
            MotionSpeed::Default,
            false,
        );
        let sample = animate_with_status(
            "proxies-group-strip-scroll-x",
            target_x / GROUP_STRIP_ANIM_SCALE_PX,
            spec,
            window,
            cx,
        );
        let next_x = (sample.value * GROUP_STRIP_ANIM_SCALE_PX).clamp(-max_x, 0.0);
        self.group_strip_scroll
            .set_offset(point(px(next_x), px(0.0)));
        if sample.status.is_settled() {
            self.group_strip_scroll
                .set_offset(point(px(target_x), px(0.0)));
            self.cancel_group_strip_animation();
        } else {
            anim.target_x = target_x;
            self.group_strip_anim = Some(anim);
            self.group_strip_animating.set(true);
        }
    }

    /// Scrolls the horizontal group chip strip so `active_group_name` stays visible whenever the
    /// active group changes (via scroll-spy or explicit group jump).
    fn sync_active_chip_scroll(
        &mut self,
        active_group_name: Option<&str>,
        strip_groups: &[ArrangedGroup],
    ) {
        if self.last_scrolled_chip_group.as_deref() == active_group_name {
            return;
        }
        self.last_scrolled_chip_group = active_group_name.map(str::to_owned);
        if let Some(active) = active_group_name
            && let Some(chip_ix) = strip_groups.iter().position(|g| g.name == active)
        {
            self.cancel_group_strip_animation();
            self.group_strip_scroll.scroll_to_item(chip_ix);
        }
    }

    /// Steps the horizontal group chip strip left (`direction < 0`) or right (`direction > 0`).
    fn step_group_strip(&mut self, direction: i32, cx: &mut Context<Self>) {
        let max_x = f32::from(self.group_strip_scroll.max_offset().x);
        if !max_x.is_finite() || max_x <= GROUP_STRIP_SCROLL_EPSILON_PX {
            return;
        }
        let viewport_w = f32::from(self.group_strip_scroll.bounds().size.width);
        let step = if viewport_w.is_finite() && viewport_w > 0.0 {
            (viewport_w * GROUP_STRIP_STEP_VIEWPORT_RATIO)
                .clamp(GROUP_STRIP_STEP_MIN_PX, GROUP_STRIP_STEP_MAX_PX)
        } else {
            GROUP_STRIP_STEP_DEFAULT_PX
        };
        let current_x = f32::from(self.group_strip_scroll.offset().x);
        let base_x = self
            .group_strip_anim
            .map_or(current_x, |anim| anim.target_x);
        let next_x = if direction < 0 {
            (base_x + step).min(0.0)
        } else {
            (base_x - step).max(-max_x)
        };
        if (next_x - base_x).abs() <= 0.5 && (next_x - current_x).abs() <= 0.5 {
            return;
        }
        if cx.reduce_motion() {
            self.cancel_group_strip_animation();
            self.group_strip_scroll
                .set_offset(point(px(next_x), px(0.0)));
        } else if let Some(anim) = &mut self.group_strip_anim {
            anim.target_x = next_x;
            self.group_strip_animating.set(true);
        } else {
            self.group_strip_anim = Some(GroupStripScrollAnim {
                start_x: current_x,
                target_x: next_x,
                seeded: false,
            });
            self.group_strip_animating.set(true);
        }
        cx.notify();
    }

    fn ensure_search_state(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextFieldState> {
        let desired_placeholder = rust_i18n::t!("proxies.search_placeholder").into_owned();
        if let Some(state) = &self.search_state {
            if state.read(cx).presentation().placeholder().as_ref() != desired_placeholder.as_str()
            {
                state.update(cx, |editor, cx| {
                    editor.set_placeholder(desired_placeholder, window, cx);
                });
            }
            return state.clone();
        }

        let initial_query = self.search_query.clone();
        let state = cx.new(|cx| {
            let mut editor = TextFieldState::new(window, cx)
                .placeholder(desired_placeholder)
                .clean_on_escape();
            if !initial_query.is_empty() {
                editor.set_value(initial_query, window, cx);
            }
            editor
        });
        let sub = cx.subscribe(&state, |this, state, ev: &TextFieldEvent, cx| {
            if matches!(ev, TextFieldEvent::Change) {
                let next = state.read(cx).value().to_string();
                if this.search_query != next {
                    this.search_query = next;
                    this.highlighted_target = None;
                    this.highlighted_group = None;
                    this.scroll_spy_lock.set(ScrollSpyLock::Unlocked);
                    cx.notify();
                }
            }
        });
        self.search_state = Some(state.clone());
        self._search_sub = Some(sub);
        state
    }

    fn resolved_active_group<'a>(
        &'a self,
        strip_groups: &'a [ArrangedGroup],
        all_groups: &'a [ProxyGroup],
        proxy_mode: ProxyMode,
    ) -> Option<&'a str> {
        if let Some(active) = self.active_group.as_deref()
            && strip_groups.iter().any(|g| g.name == active)
        {
            return Some(active);
        }
        if let Some(primary) = select_primary_selector_group(all_groups, proxy_mode)
            && strip_groups.iter().any(|g| g.name == primary.name)
        {
            return Some(primary.name.as_str());
        }
        strip_groups.first().map(|g| g.name.as_str())
    }
}

impl Render for ProxiesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let search_state = self.ensure_search_state(window, cx);
        let tokens = theme_tokens(cx);
        let store = self.store.read(cx);
        let runtime = store.runtime().clone();
        let proxies = store.proxies().clone();
        let settings = store.settings().clone();
        let delay_url = resolve_delay_test_url(&settings.syncable.default_delay_test_url);
        let delay_timeout =
            resolve_delay_test_timeout(settings.syncable.default_delay_test_timeout_ms);

        let selected_mode = match runtime.proxy_mode {
            ProxyMode::Rule => "rule",
            ProxyMode::Global => "global",
            ProxyMode::Direct => "direct",
        };
        let mode_commands = self.commands.clone();
        let mode_bar = ModeButtonGroup::new(
            "proxies-mode-bar",
            rust_i18n::t!("common.proxy_mode_label").into_owned(),
            [
                ModeOption::new("rule", rust_i18n::t!("mode.rule").into_owned()),
                ModeOption::new("global", rust_i18n::t!("mode.global").into_owned()),
                ModeOption::new("direct", rust_i18n::t!("mode.direct").into_owned()),
            ],
        )
        .size(ControlSize::Small)
        .selected(selected_mode)
        .on_change(move |selected, _, _| {
            let mode = match selected.as_ref() {
                "global" => ProxyMode::Global,
                "direct" => ProxyMode::Direct,
                _ => ProxyMode::Rule,
            };
            mode_commands.set_proxy_mode(mode);
        });

        let has_hidden_groups = runtime.proxy_mode == ProxyMode::Rule
            && proxies
                .groups
                .iter()
                .any(|g| g.hidden && g.name != GLOBAL_PROXY_GROUP);
        let visible_groups = visible_indexed_groups_for_mode_with_hidden(
            &proxies.groups,
            runtime.proxy_mode,
            self.show_hidden_groups,
        );

        let layout = verve_ui_kit::PageLayout::current(window, cx).wide();
        let mut top_strip = layout
            .column()
            .pt(layout.top())
            .pb(px(10.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(div().w_full().flex().justify_center().child(mode_bar));

        if let Some(issue) = global_mode_safety_issue(runtime.proxy_mode, &proxies.groups) {
            let global_group_name = find_global_proxy_group(&proxies.groups)
                .map(|g| g.name.clone())
                .unwrap_or_else(|| GLOBAL_PROXY_GROUP.to_owned());
            let locate_view = cx.weak_entity();
            let switch_cmd = self.commands.clone();
            let (tone, title_key, msg_key, icon_sym) = match issue {
                GlobalModeSafetyIssue::Direct => (
                    SemanticTone::Warning,
                    "safety.global_direct.title",
                    "safety.global_direct.message",
                    Symbol::WARNING,
                ),
                GlobalModeSafetyIssue::Reject => (
                    SemanticTone::Danger,
                    "safety.global_reject.title",
                    "safety.global_reject.message",
                    Symbol::BLOCK,
                ),
            };
            let choose_btn = Button::tonal(
                "proxies-global-direct-choose",
                rust_i18n::t!("safety.global_direct.choose_proxy").into_owned(),
            )
            .size(ControlSize::Small)
            .tone(tone)
            .on_activate(move |window, cx| {
                let _ = locate_view.update(cx, |this, cx| {
                    this.locate_selected_node(&global_group_name, window, cx);
                });
            });
            let rule_btn = Button::outlined(
                "proxies-global-direct-rule",
                rust_i18n::t!("safety.global_direct.switch_rule").into_owned(),
            )
            .size(ControlSize::Small)
            .tone(tone)
            .on_activate(move |_, _| {
                switch_cmd.set_proxy_mode(ProxyMode::Rule);
            });
            top_strip = top_strip.child(
                Banner::new(
                    "proxies-global-direct-banner",
                    rust_i18n::t!(msg_key).into_owned(),
                )
                .title(rust_i18n::t!(title_key).into_owned())
                .tone(tone)
                .shape(CornerShape::Radii([20.0; 4]))
                .colors(BannerColors {
                    border: Some(gpui::transparent_black()),
                    ..Default::default()
                })
                .icon(symbol_icon(icon_sym))
                .actions_content(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(choose_btn)
                        .child(rule_btn),
                ),
            );
        }

        let root = div()
            .id("proxies-page")
            .key_context(PROXIES_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &OpenProxiesSearch, window, cx| {
                this.open_and_focus_search(window, cx);
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col();

        if runtime.proxy_mode == ProxyMode::Direct {
            let switch_cmd = self.commands.clone();
            return root.child(top_strip).child(
                div().flex_1().min_h_0().w_full().child(
                    PageCanvas::new().wide().padding_top(px(4.0)).child(
                        EmptyCanvas::new(rust_i18n::t!("proxies.direct_empty.title").into_owned())
                            .inline(window.viewport_size().height < px(600.0))
                            .icon(symbol_icon(Symbol::PUBLIC).size(px(32.0)))
                            .action(
                                Button::filled(
                                    "proxies-switch-rule",
                                    rust_i18n::t!("proxies.direct_empty.switch_rule").into_owned(),
                                )
                                .size(ControlSize::Small)
                                .on_activate(move |_, _| {
                                    switch_cmd.set_proxy_mode(ProxyMode::Rule);
                                }),
                            ),
                    ),
                ),
            );
        }

        if visible_groups.is_empty() {
            let action = if runtime.kernel_running {
                let cmd = self.commands.clone();
                Button::tonal(
                    "proxies-empty-refresh",
                    rust_i18n::t!("common.refresh").into_owned(),
                )
                .size(ControlSize::Small)
                .leading_icon(symbol_icon(Symbol::REFRESH))
                .on_activate(move |_, _| cmd.refresh_proxies())
            } else {
                let cmd = self.commands.clone();
                Button::filled(
                    "proxies-start-kernel",
                    rust_i18n::t!("proxies.empty.start_kernel").into_owned(),
                )
                .size(ControlSize::Small)
                .leading_icon(symbol_icon(Symbol::PLAY_ARROW))
                .on_activate(move |_, _| cmd.start_kernel())
            };
            return root.child(top_strip).child(
                div().flex_1().min_h_0().w_full().child(
                    PageCanvas::new().wide().padding_top(px(4.0)).child(
                        EmptyCanvas::new(rust_i18n::t!("proxies.empty.title").into_owned())
                            .inline(window.viewport_size().height < px(600.0))
                            .icon(symbol_icon(Symbol::PUBLIC).size(px(32.0)))
                            .action(action),
                    ),
                ),
            );
        }

        let filters_active = self.has_active_filters();
        let cols = compute_grid_columns(f32::from(layout.content_width()));
        self.sync_layout(&proxies, runtime.proxy_mode, &visible_groups, cols);
        self.sync_scroll_spy();
        self.sync_dock_scroll(cx);
        let rendered_any_group = !self.layout.groups.is_empty();
        let strip_groups = Rc::clone(&self.layout);
        let active_group_name = self
            .resolved_active_group(&strip_groups.groups, &proxies.groups, runtime.proxy_mode)
            .map(str::to_owned);
        self.sync_active_chip_scroll(active_group_name.as_deref(), &strip_groups.groups);
        self.sync_group_strip_animation(window, cx);

        // Horizontal scrollable group selector chips respecting subscription GLOBAL.all order.
        // When search/filters are active, narrow to groups with matching members and show matched counts.
        let mut group_chips = div()
            .id("proxies-group-strip")
            .w_full()
            .overflow_x_scroll()
            .track_scroll(&self.group_strip_scroll)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0));
        for (idx, arranged) in strip_groups.groups.iter().enumerate() {
            let is_active = active_group_name.as_deref() == Some(arranged.name.as_str());
            let jump_view = cx.weak_entity();
            let jump_name = arranged.name.clone();
            let count_fg = if is_active {
                tokens.on_secondary_container
            } else {
                tokens.on_surface_variant
            };
            group_chips = group_chips.child(
                div().flex_none().child(
                    Chip::filter(
                        SharedString::from(format!("proxies-group-chip-{idx}")),
                        arranged.name.clone(),
                    )
                    .tonal(true)
                    .selected(is_active)
                    .shapes(ControlShapes {
                        resting: Some(CornerShape::Full),
                        pressed: Some(CornerShape::Radii([12.0; 4])),
                        checked: Some(CornerShape::Radii([14.0; 4])),
                    })
                    .colors(ChipColors {
                        enabled: ChipStateColors {
                            container: Some(tokens.surface_container_low),
                            label: Some(tokens.on_surface),
                            trailing: Some(tokens.on_surface_variant),
                            ..Default::default()
                        },
                        selected: ChipStateColors {
                            container: Some(tokens.secondary_container),
                            label: Some(tokens.on_secondary_container),
                            trailing: Some(tokens.on_secondary_container),
                            ..Default::default()
                        },
                        ..Default::default()
                    })
                    .trailing(
                        Text::label_medium(arranged.members.len().to_string())
                            .emphasized(true)
                            .color_override(count_fg),
                    )
                    .on_change(move |_, window, cx| {
                        let _ = jump_view.update(cx, |this, cx| {
                            this.focus_group(&jump_name, window, cx);
                        });
                    }),
                ),
            );
        }

        let strip_affordance = strip_scroll_affordance(&self.group_strip_scroll);
        self.group_strip_overflow.set(strip_affordance);
        let strip_scroll_measure = self.group_strip_scroll.clone();
        let strip_overflow_cell = Rc::clone(&self.group_strip_overflow);
        let strip_view_id = cx.entity_id();
        let strip_measure_canvas = canvas(
            move |_, _, cx| {
                let next = strip_scroll_affordance(&strip_scroll_measure);
                if strip_overflow_cell.get() != next {
                    strip_overflow_cell.set(next);
                    cx.defer(move |cx| cx.notify(strip_view_id));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_0();

        let left_scroll_view = cx.weak_entity();
        let right_scroll_view = cx.weak_entity();
        let cancel_strip_view = cx.weak_entity();
        let cancel_strip_flag = Rc::clone(&self.group_strip_animating);
        let group_strip_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .when(strip_affordance.can_scroll_left, |row| {
                row.child(
                    div().flex_none().child(
                        IconButton::standard(
                            "proxies-group-strip-scroll-left",
                            group_strip_scroll_label(true),
                            symbol_icon(Symbol::CHEVRON_LEFT),
                        )
                        .size(ControlSize::ExtraSmall)
                        .on_activate(move |_, cx| {
                            let _ = left_scroll_view.update(cx, |this, cx| {
                                this.step_group_strip(-1, cx);
                            });
                        }),
                    ),
                )
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .on_scroll(move |_, _, cx| {
                        if cancel_strip_flag.get() {
                            cancel_strip_flag.set(false);
                            let _ = cancel_strip_view.update(cx, |this, _| {
                                this.cancel_group_strip_animation();
                            });
                        }
                    })
                    .child(group_chips)
                    .when(strip_affordance.can_scroll_left, |el| {
                        el.child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left_0()
                                .w(px(GROUP_STRIP_FADE_WIDTH_PX))
                                .bg(linear_gradient(
                                    90.0,
                                    linear_color_stop(tokens.surface, 0.0),
                                    linear_color_stop(tokens.surface.opacity(0.0), 1.0),
                                )),
                        )
                    })
                    .when(strip_affordance.can_scroll_right, |el| {
                        el.child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .right_0()
                                .w(px(GROUP_STRIP_FADE_WIDTH_PX))
                                .bg(linear_gradient(
                                    270.0,
                                    linear_color_stop(tokens.surface, 0.0),
                                    linear_color_stop(tokens.surface.opacity(0.0), 1.0),
                                )),
                        )
                    })
                    .child(strip_measure_canvas),
            )
            .when(strip_affordance.can_scroll_right, |row| {
                row.child(
                    div().flex_none().child(
                        IconButton::standard(
                            "proxies-group-strip-scroll-right",
                            group_strip_scroll_label(false),
                            symbol_icon(Symbol::CHEVRON_RIGHT),
                        )
                        .size(ControlSize::ExtraSmall)
                        .on_activate(move |_, cx| {
                            let _ = right_scroll_view.update(cx, |this, cx| {
                                this.step_group_strip(1, cx);
                            });
                        }),
                    ),
                )
            });

        let search_visible = self.is_search_open();
        let search_motion = {
            let spec = current_material_theme(window, cx).motion.spec(
                MotionKind::Spatial,
                MotionSpeed::Fast,
                cx.reduce_motion(),
            );
            animate_with_status(
                "proxies-search-collapsible-motion",
                if search_visible { 1.0 } else { 0.0 },
                spec,
                window,
                cx,
            )
        };
        let search_mounted = search_visible || search_motion.is_running();
        let search_collapsible = search_mounted.then(|| {
            let clear_label = rust_i18n::t!("proxies.clear_search").into_owned();
            let search_bar = SearchBar::inline(
                "proxies-search",
                rust_i18n::t!("proxies.search_label").into_owned(),
                &search_state,
            )
            .placeholder(rust_i18n::t!("proxies.search_placeholder").into_owned())
            .leading(symbol_icon(Symbol::SEARCH))
            .clear_button(true)
            .clear_label(clear_label)
            .style(SearchStyle {
                container: Some(tokens.surface_container_high),
                content: Some(tokens.on_surface_variant),
                ..Default::default()
            });

            let top_protocols = self
                .protocol_chips
                .get_or_insert_with(|| extract_top_protocols(&visible_groups, &proxies.nodes));
            let reachable_view = cx.weak_entity();
            let udp_view = cx.weak_entity();
            let mut filter_chips = div()
                .id("proxies-filter-chips")
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    tonal_filter_chip(
                        "proxies-filter-reachable",
                        rust_i18n::t!("proxies.filter.reachable").into_owned(),
                        self.filter_reachable,
                        &tokens,
                    )
                    .on_change(move |selected, _, cx| {
                        let _ = reachable_view.update(cx, |this, cx| {
                            this.set_filter_reachable(selected, cx);
                        });
                    }),
                )
                .child(
                    tonal_filter_chip(
                        "proxies-filter-udp",
                        rust_i18n::t!("proxies.filter.udp").into_owned(),
                        self.filter_udp,
                        &tokens,
                    )
                    .on_change(move |selected, _, cx| {
                        let _ = udp_view.update(cx, |this, cx| {
                            this.set_filter_udp(selected, cx);
                        });
                    }),
                );
            for (idx, proto) in top_protocols.iter().enumerate() {
                let proto_selected = self
                    .filter_protocol
                    .as_deref()
                    .is_some_and(|cur| cur.eq_ignore_ascii_case(proto));
                let proto_view = cx.weak_entity();
                let proto_name = proto.clone();
                filter_chips = filter_chips.child(
                    tonal_filter_chip(
                        SharedString::from(format!("proxies-filter-proto-{idx}")),
                        proto.clone(),
                        proto_selected,
                        &tokens,
                    )
                    .on_change(move |_, _, cx| {
                        let _ = proto_view.update(cx, |this, cx| {
                            this.toggle_filter_protocol(&proto_name, cx);
                        });
                    }),
                );
            }
            if filters_active {
                let matched_count: usize =
                    strip_groups.groups.iter().map(|g| g.members.len()).sum();
                let total_count: usize = visible_groups.iter().map(|(_, g)| g.all.len()).sum();
                let match_pill = div()
                    .id("proxies-filter-match-count")
                    .ml_auto()
                    .flex_none()
                    .child(
                        TonalPill::new(
                            rust_i18n::t!(
                                "proxies.group_count_filtered",
                                visible = matched_count,
                                total = total_count
                            )
                            .into_owned(),
                        )
                        .tone(TonalPillTone::Secondary),
                    );
                #[cfg(any(test, feature = "test-support"))]
                let match_pill = {
                    use gpui_base::TestSupportExt as _;
                    match_pill.test_support()
                };
                filter_chips = filter_chips.child(match_pill);
            }

            let mut collapsible = BaseCollapsible::new()
                .w_full()
                .open(search_visible)
                .content(
                    div()
                        .w_full()
                        .pt(px(10.0))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(search_bar)
                        .child(filter_chips),
                );
            if search_motion.is_running() {
                collapsible = collapsible.reveal("proxies-search-reveal", search_motion.value);
            }
            collapsible
        });

        top_strip = top_strip.child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .child(group_strip_row)
                .children(search_collapsible),
        );

        // Streamlined contextual bottom FloatingActionDock (global actions only; per-group sort
        // and locate remain on each group header).
        let search_toggle_view = cx.weak_entity();
        let search_toggle_label = rust_i18n::t!("proxies.search_label").into_owned();
        let search_toggle_btn = Tooltip::plain(
            "proxies-dock-search-tip",
            if search_visible {
                IconButton::tonal(
                    "proxies-dock-search",
                    search_toggle_label.clone(),
                    symbol_icon(Symbol::SEARCH),
                )
            } else {
                IconButton::standard(
                    "proxies-dock-search",
                    search_toggle_label.clone(),
                    symbol_icon(Symbol::SEARCH),
                )
            }
            .size(ControlSize::Small)
            .on_activate(move |window, cx| {
                let _ = search_toggle_view.update(cx, |this, cx| {
                    this.toggle_search_open(window, cx);
                });
            }),
            search_toggle_label,
        );

        let any_testing = !proxies.delay_testing.is_empty();
        let test_all_commands = self.commands.clone();
        let test_all_url = delay_url.clone();
        let test_all_btn = Button::filled(
            "proxies-test-all",
            rust_i18n::t!("proxies.test_all").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::SPEED))
        .disabled(!runtime.kernel_running)
        .loading(any_testing)
        .on_activate(move |_, _| {
            test_all_commands.test_all_groups_delay(test_all_url.clone(), delay_timeout);
            test_all_commands.notify_info(rust_i18n::t!("proxies.testing_all_toast").into_owned());
        });

        let hidden_toggle_btn = has_hidden_groups.then(|| {
            let toggle_view = cx.weak_entity();
            let label = if self.show_hidden_groups {
                rust_i18n::t!("proxies.hide_hidden_groups").into_owned()
            } else {
                rust_i18n::t!("proxies.show_hidden_groups").into_owned()
            };
            let icon = if self.show_hidden_groups {
                symbol_icon(Symbol::VISIBILITY)
            } else {
                symbol_icon(Symbol::VISIBILITY_OFF)
            };
            Tooltip::plain(
                "proxies-toggle-hidden-tip",
                if self.show_hidden_groups {
                    IconButton::tonal("proxies-toggle-hidden", label.clone(), icon)
                } else {
                    IconButton::standard("proxies-toggle-hidden", label.clone(), icon)
                }
                .size(ControlSize::Small)
                .on_activate(move |_, cx| {
                    let _ = toggle_view.update(cx, |this, cx| {
                        this.toggle_show_hidden_groups(cx);
                    });
                }),
                label,
            )
        });

        let refresh_commands = self.commands.clone();
        let refresh_label = rust_i18n::t!("common.refresh").into_owned();
        let refresh_btn = Tooltip::plain(
            "proxies-refresh-tip",
            IconButton::standard(
                "proxies-refresh",
                refresh_label.clone(),
                symbol_icon(Symbol::REFRESH),
            )
            .size(ControlSize::Small)
            .on_activate(move |_, _| refresh_commands.refresh_proxies()),
            refresh_label,
        );

        let provider_count = proxies.providers.len();
        let providers_view = cx.weak_entity();
        let mut providers_btn = Button::tonal(
            "proxies-providers",
            rust_i18n::t!("proxies.providers.button").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CLOUD_DOWNLOAD))
        .on_activate(move |window, cx| {
            let _ = providers_view.update(cx, |this, cx| {
                this.open_providers_sheet(window, cx);
            });
        });
        if provider_count > 0 {
            providers_btn =
                providers_btn.trailing_icon(Badge::standalone_count(provider_count, 99));
        }

        let mut floating_dock = FloatingActionDock::new(
            "proxies-floating-dock",
            rust_i18n::t!("proxies.title").into_owned(),
        )
        .scroll_state(&self.dock_scroll_state)
        .scroll_behavior(ToolbarScrollBehavior {
            exit_direction: Some(ToolbarExitDirection::Bottom),
            ..Default::default()
        })
        .child(search_toggle_btn)
        .child(test_all_btn);
        if let Some(btn) = hidden_toggle_btn {
            floating_dock = floating_dock.child(btn);
        }
        let floating_dock = floating_dock
            .child(DockDivider::new())
            .child(refresh_btn)
            .child(providers_btn);

        let body: AnyElement = if filters_active && !rendered_any_group {
            let clear_view = cx.weak_entity();
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    PageCanvas::new().wide().padding_top(px(4.0)).child(
                        EmptyCanvas::new(rust_i18n::t!("proxies.search_empty.title").into_owned())
                            .inline(window.viewport_size().height < px(680.0))
                            .icon(symbol_icon(Symbol::SEARCH).size(px(32.0)))
                            .action(
                                Button::tonal(
                                    "proxies-clear-search",
                                    rust_i18n::t!("proxies.clear_search").into_owned(),
                                )
                                .size(ControlSize::Small)
                                .leading_icon(symbol_icon(Symbol::CLOSE))
                                .on_activate(move |window, cx| {
                                    let _ = clear_view.update(cx, |this, cx| {
                                        this.clear_all_filters(window, cx);
                                    });
                                }),
                            ),
                    ),
                )
                .into_any_element()
        } else {
            let probe = ProbeSettings {
                url: delay_url,
                timeout: delay_timeout,
                kernel_running: runtime.kernel_running,
            };
            let list = v_virtual_list(
                cx.entity(),
                "proxies-list",
                Rc::clone(&self.row_sizes),
                move |this, range, window, cx| {
                    let layout = Rc::clone(&this.layout);
                    let proxies = Arc::clone(this.store.read(cx).proxies());
                    let tokens = theme_tokens(cx);
                    let row_motion = (!cx.reduce_motion()).then(|| {
                        let motion = current_material_theme(window, cx).motion;
                        RowMotion {
                            spatial: motion.spec(MotionKind::Spatial, MotionSpeed::Fast, false),
                            effects: motion.spec(MotionKind::Effects, MotionSpeed::Fast, false),
                        }
                    });
                    range
                        .map(|ix| {
                            this.render_list_row(
                                &layout, ix, &proxies, &probe, &tokens, row_motion, window, cx,
                            )
                        })
                        .collect::<Vec<_>>()
                },
            )
            .track_scroll(&self.list_scroll)
            .pb(px(FLOATING_DOCK_CLEARANCE_PX));

            let spy_scroll = self.list_scroll.clone();
            let spy_layout = Rc::clone(&self.layout);
            let spy_lock = Rc::clone(&self.scroll_spy_lock);
            let spy_dock_top = Rc::clone(&self.last_dock_scroll_top);
            let spy_rendered_group = active_group_name.clone();
            let spy_view_id = cx.entity_id();
            let list_spy_canvas = canvas(
                move |_, _, cx| {
                    let raw_y = f32::from(spy_scroll.offset().y);
                    let viewport_h = f32::from(spy_scroll.bounds().size.height);
                    let clamped_top = spy_layout.clamped_scroll_top(
                        raw_y,
                        viewport_h,
                        FLOATING_DOCK_CLEARANCE_PX,
                    );
                    let dock_moved = (clamped_top - spy_dock_top.get()).abs() > 0.5;
                    let group_changed = match spy_lock.get() {
                        ScrollSpyLock::PendingReveal => {
                            spy_lock.set(ScrollSpyLock::LockedAt(clamped_top));
                            false
                        }
                        ScrollSpyLock::LockedAt(locked_top)
                            if (clamped_top - locked_top).abs() <= SCROLL_SPY_UNLOCK_DELTA_PX =>
                        {
                            false
                        }
                        ScrollSpyLock::LockedAt(_) => {
                            spy_lock.set(ScrollSpyLock::Unlocked);
                            let resolved = spy_layout.active_group_at_scroll(
                                clamped_top,
                                viewport_h,
                                FLOATING_DOCK_CLEARANCE_PX,
                            );
                            resolved.is_some() && resolved != spy_rendered_group.as_deref()
                        }
                        ScrollSpyLock::Unlocked => {
                            let resolved = spy_layout.active_group_at_scroll(
                                clamped_top,
                                viewport_h,
                                FLOATING_DOCK_CLEARANCE_PX,
                            );
                            resolved.is_some() && resolved != spy_rendered_group.as_deref()
                        }
                    };
                    if dock_moved || group_changed {
                        cx.defer(move |cx| cx.notify(spy_view_id));
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_0();

            let unlock_view = cx.weak_entity();
            let unlock_lock = Rc::clone(&self.scroll_spy_lock);
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .on_scroll(move |event, _, cx| {
                    let gesture_ended = matches!(event.touch_phase, TouchPhase::Ended);
                    // Fast path: skip Entity::update on normal wheel scrolling once unlocked.
                    if !gesture_ended && unlock_lock.get() == ScrollSpyLock::Unlocked {
                        return;
                    }
                    let vertical = match event.delta {
                        ScrollDelta::Pixels(p) => f32::from(p.y).abs() > f32::EPSILON,
                        ScrollDelta::Lines(l) => l.y.abs() > f32::EPSILON,
                    };
                    if vertical || gesture_ended {
                        let _ = unlock_view.update(cx, |this, cx| {
                            let mut changed = false;
                            if vertical && this.scroll_spy_lock.get() != ScrollSpyLock::Unlocked {
                                this.scroll_spy_lock.set(ScrollSpyLock::Unlocked);
                                changed |= this.sync_scroll_spy();
                            }
                            if gesture_ended {
                                this.dock_scroll_state.update(cx, |state, cx| {
                                    state.settle(0.0, cx);
                                });
                                changed = true;
                            }
                            if changed {
                                cx.notify();
                            }
                        });
                    }
                })
                .child(list)
                .child(Scrollbar::vertical(
                    "proxies-list-scrollbar",
                    &self.list_scroll,
                ))
                .child(list_spy_canvas)
                .into_any_element()
        };

        root.child(top_strip).child(body).child(floating_dock)
    }
}
