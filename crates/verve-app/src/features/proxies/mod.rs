//! Proxies feature slice: Editorial Sanctuary top strip with centered `ModeButtonGroup`,
//! horizontal scrollable group selector `Chip` strip, toggleable pill search input,
//! borderless tonal proxy groups with fluid multi-column virtualized node tiles,
//! contextual bottom `FloatingActionDock`, and floating external proxy providers `SideSheet`.

mod group_card;
pub mod model;
pub mod providers_sheet;
#[cfg(test)]
mod scroll_tests;

pub use model::{
    ArrangedGroup, GLOBAL_PROXY_GROUP, ProxyLayoutKey, ProxyListLayout, ProxyListRow,
    ProxySortMode, build_proxy_list_layout, compute_grid_columns, filter_group_members,
    is_group_fixed, is_group_selectable, proxy_layout_key, proxy_topology_fingerprint,
    select_primary_selector_group, sort_group_members, visible_groups_for_mode,
};
pub use providers_sheet::ProxyProvidersSheet;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    Pixels, Render, ScrollDelta, ScrollHandle, ScrollStrategy, SharedString, Size,
    StatefulInteractiveElement, Styled, Subscription, Window, canvas, div, point,
    prelude::FluentBuilder, px, size,
};
use gpui_base::{VirtualListScrollHandle, v_virtual_list};
use gpui_material::foundation::current_material_theme;
use gpui_material::theme::{CornerShape, MotionKind, MotionSpeed};
use gpui_material::{
    Badge, Banner, BannerColors, Button, ButtonVariant, Chip, ChipColors, ChipStateColors,
    ControlShapes, ControlSize, IconButton, Menu, MenuItem, Scrollbar, SemanticTone, Text,
    TextField, TextFieldColorOverrides, TextFieldColors, TextFieldEvent, TextFieldState, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::kernel::{ProxyGroup, ProxyMode};
use verve_core::{DomainKind, Revision};
use verve_ui_kit::{
    DisclosureReveal, DockDivider, EmptyCanvas, FloatingActionDock, ModeButtonGroup, ModeOption,
    MorphLoader, PageCanvas, editorial_menu_style, theme_tokens,
};

use crate::bridge::proxy_groups::{
    find_global_proxy_group, is_global_mode_on_direct, visible_indexed_groups_for_mode,
};
use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::i18n::{AppLocale, current_locale};
use crate::shell::nav::symbol_icon;
use crate::shell::{ShellHandle, SideSheetSpec};

use group_card::{EDITORIAL_PAGE_PADDING_X, EDITORIAL_WIDE_MAX_WIDTH, ProbeSettings};
use model::{resolve_delay_test_timeout, resolve_delay_test_url};

const PROVIDERS_SHEET_WIDTH_PX: f32 = 460.0;
const FLOATING_DOCK_CLEARANCE_PX: f32 = 108.0;
const MAX_EDITORIAL_GRID_WIDTH_PX: f32 = 1100.0;
const SCROLL_SPY_UNLOCK_DELTA_PX: f32 = 1.0;
const GROUP_STRIP_SCROLL_EPSILON_PX: f32 = 1.0;
const GROUP_STRIP_STEP_MIN_PX: f32 = 160.0;
const GROUP_STRIP_STEP_MAX_PX: f32 = 320.0;
const GROUP_STRIP_STEP_DEFAULT_PX: f32 = 220.0;
const GROUP_STRIP_STEP_VIEWPORT_RATIO: f32 = 0.65;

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
    list_scroll: VirtualListScrollHandle,
    group_strip_scroll: ScrollHandle,
    group_strip_overflow: Rc<Cell<GroupStripOverflow>>,
    scroll_spy_lock: Rc<Cell<ScrollSpyLock>>,
    last_scrolled_chip_group: Option<String>,
    layout: Rc<ProxyListLayout>,
    row_sizes: Rc<Vec<Size<Pixels>>>,
    layout_builds: usize,
    topology_cache: Option<(Revision, ProxyMode, u64)>,
    pending_reveal: Option<(String, Option<String>)>,
    search_state: Option<Entity<TextFieldState>>,
    _search_sub: Option<Subscription>,
    search_query: String,
    search_open: bool,
    active_group: Option<String>,
    collapsed_groups: HashSet<String>,
    group_sort_modes: HashMap<String, ProxySortMode>,
    highlighted_target: Option<(String, String)>,
    highlighted_group: Option<String>,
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
        let store_sub = cx.subscribe(&store, |_, _, ev: &DomainChanged, cx| {
            if matches!(
                ev.0,
                DomainKind::Runtime | DomainKind::Proxies | DomainKind::Settings
            ) {
                cx.notify();
            }
        });
        Self {
            store,
            commands,
            shell,
            list_scroll: VirtualListScrollHandle::new(),
            group_strip_scroll: ScrollHandle::new(),
            group_strip_overflow: Rc::new(Cell::new(GroupStripOverflow::default())),
            scroll_spy_lock: Rc::new(Cell::new(ScrollSpyLock::Unlocked)),
            last_scrolled_chip_group: None,
            layout: Rc::default(),
            row_sizes: Rc::default(),
            layout_builds: 0,
            topology_cache: None,
            pending_reveal: None,
            search_state: None,
            _search_sub: None,
            search_query: String::new(),
            search_open: false,
            active_group: None,
            collapsed_groups: HashSet::new(),
            group_sort_modes: HashMap::new(),
            highlighted_target: None,
            highlighted_group: None,
            _store_sub: store_sub,
        }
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

    /// Returns `true` when the pill search bar is currently expanded or has an active query.
    pub fn is_search_open(&self) -> bool {
        self.search_open || !self.search_query.is_empty()
    }

    /// Toggles visibility of the pill search bar, clearing any active query when closed.
    pub fn toggle_search_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_search_open() {
            self.search_open = false;
            if !self.search_query.is_empty() {
                self.clear_search(window, cx);
            } else {
                cx.notify();
            }
        } else {
            self.search_open = true;
            let state = self.ensure_search_state(window, cx);
            state.update(cx, |editor, cx| {
                editor.focus(window, cx);
            });
            cx.notify();
        }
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

    /// Expands `group_name`, clears any search filter hiding it, highlights its card, and schedules
    /// scrolling to its header row. Returns `true` if `group_name` exists in `ProxiesSlice::groups`.
    pub fn focus_group(
        &mut self,
        group_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let exists = self
            .store
            .read(cx)
            .proxies()
            .groups
            .iter()
            .any(|g| g.name == group_name);
        if !exists {
            return false;
        }

        self.collapsed_groups.remove(group_name);
        if !self.search_query.trim().is_empty() {
            self.search_query.clear();
            if let Some(state) = &self.search_state {
                state.update(cx, |editor, cx| {
                    editor.set_value(String::new(), window, cx);
                });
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

        if !self.search_query.trim().is_empty() {
            let single = [selected.clone()];
            let visible = filter_group_members(&single, &proxies.nodes, &self.search_query);
            if visible.is_empty() {
                self.search_query.clear();
                if let Some(state) = &self.search_state {
                    state.update(cx, |editor, cx| {
                        editor.set_value(String::new(), window, cx);
                    });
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

    /// Rebuilds the cached rows when their inputs changed and applies any pending scroll.
    fn sync_layout(
        &mut self,
        proxies: &verve_core::ProxiesSlice,
        mode: ProxyMode,
        visible: &[(usize, &ProxyGroup)],
        columns: usize,
    ) {
        let topology = match self.topology_cache {
            Some((revision, cached_mode, fingerprint))
                if revision == proxies.revision && cached_mode == mode =>
            {
                fingerprint
            }
            _ => {
                let fingerprint = proxy_topology_fingerprint(visible, &proxies.nodes);
                self.topology_cache = Some((proxies.revision, mode, fingerprint));
                fingerprint
            }
        };
        let sorts = &self.group_sort_modes;
        let sort_of = |name: &str| sorts.get(name).copied().unwrap_or_default();
        let key = proxy_layout_key(
            visible,
            &proxies.nodes,
            &proxies.delay_testing,
            topology,
            &self.search_query,
            &sort_of,
            &self.collapsed_groups,
            columns,
        );
        let mut rebuilt = false;
        if key != self.layout.key || self.row_sizes.len() != self.layout.rows.len() {
            let layout = build_proxy_list_layout(
                key,
                visible,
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

    /// Scrolls the horizontal group chip strip so `active_group_name` stays visible whenever the
    /// active group changes (via scroll-spy or explicit group jump).
    fn sync_active_chip_scroll(
        &mut self,
        active_group_name: Option<&str>,
        visible_groups: &[(usize, &ProxyGroup)],
    ) {
        if self.last_scrolled_chip_group.as_deref() == active_group_name {
            return;
        }
        self.last_scrolled_chip_group = active_group_name.map(str::to_owned);
        if let Some(active) = active_group_name
            && let Some(chip_ix) = visible_groups.iter().position(|(_, g)| g.name == active)
        {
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
        let next_x = if direction < 0 {
            (current_x + step).min(0.0)
        } else {
            (current_x - step).max(-max_x)
        };
        if (next_x - current_x).abs() > 0.5 {
            self.group_strip_scroll
                .set_offset(point(px(next_x), px(0.0)));
            cx.notify();
        }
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
        visible_groups: &[(usize, &'a ProxyGroup)],
        all_groups: &'a [ProxyGroup],
        proxy_mode: ProxyMode,
    ) -> Option<&'a str> {
        if let Some(active) = self.active_group.as_deref()
            && visible_groups.iter().any(|(_, g)| g.name == active)
        {
            return Some(active);
        }
        select_primary_selector_group(all_groups, proxy_mode)
            .map(|g| g.name.as_str())
            .or_else(|| visible_groups.first().map(|(_, g)| g.name.as_str()))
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

        let visible_groups = visible_indexed_groups_for_mode(&proxies.groups, runtime.proxy_mode);

        let mut top_strip = div()
            .w_full()
            .max_w(px(EDITORIAL_WIDE_MAX_WIDTH))
            .mx_auto()
            .px(px(EDITORIAL_PAGE_PADDING_X))
            .pt(px(12.0))
            .pb(px(10.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(div().w_full().flex().justify_center().child(mode_bar));

        if is_global_mode_on_direct(runtime.proxy_mode, &proxies.groups) {
            let global_group_name = find_global_proxy_group(&proxies.groups)
                .map(|g| g.name.clone())
                .unwrap_or_else(|| GLOBAL_PROXY_GROUP.to_owned());
            let locate_view = cx.weak_entity();
            let switch_cmd = self.commands.clone();
            let choose_btn = Button::tonal(
                "proxies-global-direct-choose",
                rust_i18n::t!("safety.global_direct.choose_proxy").into_owned(),
            )
            .size(ControlSize::Small)
            .tone(SemanticTone::Warning)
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
            .tone(SemanticTone::Warning)
            .on_activate(move |_, _| {
                switch_cmd.set_proxy_mode(ProxyMode::Rule);
            });
            top_strip = top_strip.child(
                Banner::new(
                    "proxies-global-direct-banner",
                    rust_i18n::t!("safety.global_direct.message").into_owned(),
                )
                .title(rust_i18n::t!("safety.global_direct.title").into_owned())
                .tone(SemanticTone::Warning)
                .shape(CornerShape::Radii([20.0; 4]))
                .colors(BannerColors {
                    border: Some(gpui::transparent_black()),
                    ..Default::default()
                })
                .icon(symbol_icon(Symbol::WARNING))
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
            .relative()
            .size_full()
            .flex()
            .flex_col();

        if runtime.proxy_mode == ProxyMode::Direct {
            let switch_cmd = self.commands.clone();
            return root.child(top_strip).child(
                div().flex_1().min_h_0().w_full().child(
                    PageCanvas::new().wide().child(
                        EmptyCanvas::new(rust_i18n::t!("proxies.direct_empty.title").into_owned())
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
                    PageCanvas::new().wide().child(
                        EmptyCanvas::new(rust_i18n::t!("proxies.empty.title").into_owned())
                            .icon(symbol_icon(Symbol::PUBLIC).size(px(32.0)))
                            .action(action),
                    ),
                ),
            );
        }

        let search_active = !self.search_query.trim().is_empty();
        let effective_grid_width =
            f32::from(window.viewport_size().width).min(MAX_EDITORIAL_GRID_WIDTH_PX);
        let cols = compute_grid_columns(effective_grid_width);
        self.sync_layout(&proxies, runtime.proxy_mode, &visible_groups, cols);
        self.sync_scroll_spy();
        let rendered_any_group = !self.layout.groups.is_empty();
        let active_group_name = self
            .resolved_active_group(&visible_groups, &proxies.groups, runtime.proxy_mode)
            .map(str::to_owned);
        self.sync_active_chip_scroll(active_group_name.as_deref(), &visible_groups);

        // Horizontal scrollable group selector chips respecting subscription GLOBAL.all order.
        let mut group_chips = div()
            .id("proxies-group-strip")
            .w_full()
            .overflow_x_scroll()
            .track_scroll(&self.group_strip_scroll)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0));
        for (idx, (_, group)) in visible_groups.iter().enumerate() {
            let is_active = active_group_name.as_deref() == Some(group.name.as_str());
            let jump_view = cx.weak_entity();
            let jump_name = group.name.clone();
            let count_fg = if is_active {
                tokens.on_secondary_container
            } else {
                tokens.on_surface_variant
            };
            group_chips = group_chips.child(
                div().flex_none().child(
                    Chip::filter(
                        SharedString::from(format!("proxies-group-chip-{idx}")),
                        group.name.clone(),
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
                        Text::label_medium(group.all.len().to_string())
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
                    .child(group_chips)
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
        top_strip = top_strip.child(group_strip_row);

        let search_visible = self.is_search_open();
        if search_visible {
            let search_field = TextField::filled(
                "proxies-search",
                rust_i18n::t!("proxies.search_label").into_owned(),
                &search_state,
            )
            .show_label(false)
            .shape(CornerShape::Full)
            .indicator_width(px(0.0), px(0.0))
            .colors(TextFieldColors {
                unfocused: TextFieldColorOverrides {
                    container: Some(tokens.surface_container_high),
                    ..Default::default()
                },
                focused: TextFieldColorOverrides {
                    container: Some(tokens.surface_container_highest),
                    ..Default::default()
                },
                ..Default::default()
            })
            .leading(symbol_icon(Symbol::SEARCH))
            .clearable(true)
            .clear_label(rust_i18n::t!("proxies.clear_search").into_owned())
            .min_height(px(42.0));
            top_strip = top_strip.child(DisclosureReveal::new(
                "proxies-search-reveal",
                div().w_full().child(search_field),
            ));
        }

        // Contextual bottom FloatingActionDock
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
        let test_all_icon: AnyElement = if any_testing {
            MorphLoader::new(
                "proxies-dock-test-all-loader",
                rust_i18n::t!("proxies.test_all").into_owned(),
            )
            .size(px(16.0))
            .color(tokens.on_primary)
            .into_any_element()
        } else {
            symbol_icon(Symbol::SPEED).into_any_element()
        };
        let test_all_btn = Button::filled(
            "proxies-test-all",
            rust_i18n::t!("proxies.test_all").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(test_all_icon)
        .disabled(any_testing)
        .on_activate(move |_, _| {
            test_all_commands.test_all_groups_delay(test_all_url.clone(), delay_timeout);
            test_all_commands.notify_info(rust_i18n::t!("proxies.testing_all_toast").into_owned());
        });

        let active_sort = active_group_name
            .as_deref()
            .map(|name| self.group_sort_mode(name))
            .unwrap_or_default();
        let dock_sort_items: Vec<MenuItem> = [
            ProxySortMode::Default,
            ProxySortMode::Latency,
            ProxySortMode::Name,
        ]
        .into_iter()
        .map(|mode| {
            let sort_view = cx.weak_entity();
            MenuItem::new(
                format!("proxies-dock-sort-{}", mode.id_str()),
                mode.localized_label(),
            )
            .checked(active_sort == mode)
            .on_activate(move |_, cx| {
                let _ = sort_view.update(cx, |this, cx| {
                    this.set_all_visible_sort_mode(mode, cx);
                });
            })
        })
        .collect();
        let dock_sort_trigger = Button::new("proxies-dock-sort", active_sort.localized_label())
            .size(ControlSize::Small)
            .variant(if active_sort == ProxySortMode::Default {
                ButtonVariant::Text
            } else {
                ButtonVariant::FilledTonal
            })
            .leading_icon(symbol_icon(Symbol::SORT));
        let dock_sort_menu =
            Menu::new("proxies-dock-sort-menu", dock_sort_trigger, dock_sort_items)
                .appearance(editorial_menu_style());

        let locate_target = active_group_name
            .as_deref()
            .and_then(|name| visible_groups.iter().find(|(_, g)| g.name == name))
            .filter(|(_, g)| g.now.is_some())
            .or_else(|| visible_groups.iter().find(|(_, g)| g.now.is_some()))
            .map(|(_, g)| g.name.clone());
        let locate_view = cx.weak_entity();
        let locate_target_for_click = locate_target.clone();
        let dock_locate_label = rust_i18n::t!("proxies.locate_tooltip").into_owned();
        let dock_locate_btn = Tooltip::plain(
            "proxies-dock-locate-tip",
            IconButton::standard(
                "proxies-dock-locate",
                dock_locate_label.clone(),
                symbol_icon(Symbol::MY_LOCATION),
            )
            .size(ControlSize::Small)
            .disabled(locate_target.is_none())
            .on_activate(move |window, cx| {
                if let Some(target) = &locate_target_for_click {
                    let _ = locate_view.update(cx, |this, cx| {
                        this.locate_selected_node(target, window, cx);
                    });
                }
            }),
            dock_locate_label,
        );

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

        let floating_dock = FloatingActionDock::new(
            "proxies-floating-dock",
            rust_i18n::t!("proxies.title").into_owned(),
        )
        .child(search_toggle_btn)
        .child(test_all_btn)
        .child(dock_sort_menu)
        .child(dock_locate_btn)
        .child(DockDivider::new())
        .child(refresh_btn)
        .child(providers_btn);

        let body: AnyElement = if search_active && !rendered_any_group {
            let clear_view = cx.weak_entity();
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    PageCanvas::new().wide().child(
                        EmptyCanvas::new(rust_i18n::t!("proxies.search_empty.title").into_owned())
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
                                        this.clear_search(window, cx);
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
                        current_material_theme(window, cx).motion.spec(
                            MotionKind::Spatial,
                            MotionSpeed::Fast,
                            false,
                        )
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
                    match spy_lock.get() {
                        ScrollSpyLock::PendingReveal => {
                            spy_lock.set(ScrollSpyLock::LockedAt(clamped_top));
                            return;
                        }
                        ScrollSpyLock::LockedAt(locked_top)
                            if (clamped_top - locked_top).abs() <= SCROLL_SPY_UNLOCK_DELTA_PX =>
                        {
                            return;
                        }
                        ScrollSpyLock::LockedAt(_) => {
                            spy_lock.set(ScrollSpyLock::Unlocked);
                        }
                        ScrollSpyLock::Unlocked => {}
                    }
                    let resolved = spy_layout.active_group_at_scroll(
                        clamped_top,
                        viewport_h,
                        FLOATING_DOCK_CLEARANCE_PX,
                    );
                    if resolved.is_some() && resolved != spy_rendered_group.as_deref() {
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
                    // Fast path: skip Entity::update on normal wheel scrolling once unlocked.
                    if unlock_lock.get() == ScrollSpyLock::Unlocked {
                        return;
                    }
                    let vertical = match event.delta {
                        ScrollDelta::Pixels(p) => f32::from(p.y).abs() > f32::EPSILON,
                        ScrollDelta::Lines(l) => l.y.abs() > f32::EPSILON,
                    };
                    if vertical {
                        let _ = unlock_view.update(cx, |this, cx| {
                            if this.scroll_spy_lock.get() != ScrollSpyLock::Unlocked {
                                this.scroll_spy_lock.set(ScrollSpyLock::Unlocked);
                                if this.sync_scroll_spy() {
                                    cx.notify();
                                }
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
