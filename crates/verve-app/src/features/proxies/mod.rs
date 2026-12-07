//! Proxies feature slice: 1-row routing mode header, global search, collapsible proxy groups,
//! compact per-group sorting/locating/batch latency probing, adaptive multi-column node grid,
//! and external proxy providers side sheet.

mod group_card;
pub mod model;
pub mod providers_sheet;

pub use model::{
    ArrangedGroup, GLOBAL_PROXY_GROUP, ProxyLayoutKey, ProxyListLayout, ProxyListRow,
    ProxySortMode, build_proxy_list_layout, compute_grid_columns, filter_group_members,
    is_group_fixed, is_group_selectable, proxy_layout_key, proxy_topology_fingerprint,
    select_primary_selector_group, sort_group_members, visible_groups_for_mode,
};
pub use providers_sheet::ProxyProvidersSheet;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Pixels, Render, ScrollStrategy, Size, Styled, Subscription, Window, div, px, size,
};
use gpui_base::{VirtualListScrollHandle, v_virtual_list};
use gpui_material::{
    Badge, Banner, Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ButtonVariant,
    ControlSize, SemanticTone, TextField, TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::kernel::{ProxyGroup, ProxyMode};
use verve_core::{DomainKind, Revision};
use verve_ui_kit::{EmptyState, segmented_group, theme_tokens};

use crate::bridge::proxy_groups::{find_global_proxy_group, is_global_mode_on_direct};
use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::symbol_icon;
use crate::shell::{ShellHandle, SideSheetSpec};

use group_card::ProbeSettings;
use model::{resolve_delay_test_timeout, resolve_delay_test_url};

const PROVIDERS_SHEET_WIDTH_PX: f32 = 460.0;

/// Vertical feature view for inspecting proxy groups, searching/sorting nodes,
/// switching outbound selectors, and running single/group/all latency probes.
pub struct ProxiesView {
    store: Entity<UiStore>,
    pub(super) commands: CommandDispatcher,
    shell: ShellHandle,
    list_scroll: VirtualListScrollHandle,
    layout: Rc<ProxyListLayout>,
    row_sizes: Rc<Vec<Size<Pixels>>>,
    layout_builds: usize,
    topology_cache: Option<(Revision, ProxyMode, u64)>,
    pending_reveal: Option<(String, Option<String>)>,
    search_state: Option<Entity<TextFieldState>>,
    _search_sub: Option<Subscription>,
    search_query: String,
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
            layout: Rc::default(),
            row_sizes: Rc::default(),
            layout_builds: 0,
            topology_cache: None,
            pending_reveal: None,
            search_state: None,
            _search_sub: None,
            search_query: String::new(),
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
        self.highlighted_target = None;
        self.highlighted_group = None;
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

    /// Returns the proxy group name currently highlighted by a rule-jump focus action, if any.
    pub fn highlighted_group(&self) -> Option<&str> {
        self.highlighted_group.as_deref()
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
        }
        if let Some((group, member)) = self.pending_reveal.take()
            && let Some(ix) = self.layout.row_of(&group, member.as_deref())
        {
            self.list_scroll.scroll_to_item(ix, ScrollStrategy::Center);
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
                    cx.notify();
                }
            }
        });
        self.search_state = Some(state.clone());
        self._search_sub = Some(sub);
        state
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
        let mode_bar = segmented_group(
            ButtonGroup::connected(
                "proxies-mode-bar",
                rust_i18n::t!("common.proxy_mode_label").into_owned(),
                [
                    ButtonGroupItem::new("rule", rust_i18n::t!("mode.rule").into_owned()),
                    ButtonGroupItem::new("global", rust_i18n::t!("mode.global").into_owned()),
                    ButtonGroupItem::new("direct", rust_i18n::t!("mode.direct").into_owned()),
                ],
            )
            .size(ControlSize::Small)
            .selection(ButtonGroupSelection::SingleRequired, [selected_mode.into()])
            .on_change(move |selected, _, _| {
                if let Some(first) = selected.first() {
                    let mode = match first.as_ref() {
                        "global" => ProxyMode::Global,
                        "direct" => ProxyMode::Direct,
                        _ => ProxyMode::Rule,
                    };
                    mode_commands.set_proxy_mode(mode);
                }
            }),
        );

        let visible_groups = visible_groups_for_mode(&proxies.groups, runtime.proxy_mode);

        let mut root = div()
            .id("proxies-page")
            .size_full()
            .pt(px(16.0))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .w_full()
                    .px(px(16.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tokens.on_surface)
                            .child(rust_i18n::t!("proxies.title").into_owned()),
                    )
                    .child(mode_bar),
            );

        if is_global_mode_on_direct(runtime.proxy_mode, &proxies.groups) {
            let global_group_name = find_global_proxy_group(&proxies.groups)
                .map(|g| g.name.clone())
                .unwrap_or_else(|| GLOBAL_PROXY_GROUP.to_owned());
            let locate_view = cx.weak_entity();
            let switch_cmd = self.commands.clone();
            let choose_btn = Button::new(
                "proxies-global-direct-choose",
                rust_i18n::t!("safety.global_direct.choose_proxy").into_owned(),
            )
            .size(ControlSize::Small)
            .variant(ButtonVariant::FilledTonal)
            .tone(SemanticTone::Warning)
            .on_activate(move |window, cx| {
                let _ = locate_view.update(cx, |this, cx| {
                    this.locate_selected_node(&global_group_name, window, cx);
                });
            });
            let rule_btn = Button::new(
                "proxies-global-direct-rule",
                rust_i18n::t!("safety.global_direct.switch_rule").into_owned(),
            )
            .size(ControlSize::Small)
            .variant(ButtonVariant::Outlined)
            .tone(SemanticTone::Warning)
            .on_activate(move |_, _| {
                switch_cmd.set_proxy_mode(ProxyMode::Rule);
            });
            root = root.child(
                div().w_full().px(px(16.0)).child(
                    Banner::new(
                        "proxies-global-direct-banner",
                        rust_i18n::t!("safety.global_direct.message").into_owned(),
                    )
                    .title(rust_i18n::t!("safety.global_direct.title").into_owned())
                    .tone(SemanticTone::Warning)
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
                ),
            );
        }

        if runtime.proxy_mode == ProxyMode::Direct {
            let switch_cmd = self.commands.clone();
            return root.child(
                EmptyState::new(rust_i18n::t!("proxies.direct_empty.title").into_owned(), "")
                    .action(
                        Button::new(
                            "proxies-switch-rule",
                            rust_i18n::t!("proxies.direct_empty.switch_rule").into_owned(),
                        )
                        .size(ControlSize::Small)
                        .variant(ButtonVariant::FilledTonal)
                        .on_activate(move |_, _| {
                            switch_cmd.set_proxy_mode(ProxyMode::Rule);
                        }),
                    ),
            );
        }

        if visible_groups.is_empty() {
            let action = if runtime.kernel_running {
                let cmd = self.commands.clone();
                Button::new(
                    "proxies-empty-refresh",
                    rust_i18n::t!("common.refresh").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::FilledTonal)
                .leading_icon(symbol_icon(Symbol::REFRESH))
                .on_activate(move |_, _| cmd.refresh_proxies())
            } else {
                let cmd = self.commands.clone();
                Button::new(
                    "proxies-start-kernel",
                    rust_i18n::t!("proxies.empty.start_kernel").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::Filled)
                .leading_icon(symbol_icon(Symbol::PLAY_ARROW))
                .on_activate(move |_, _| cmd.start_kernel())
            };
            return root.child(
                EmptyState::new(rust_i18n::t!("proxies.empty.title").into_owned(), "")
                    .action(action),
            );
        }

        let search_field = div().flex_1().min_w(px(180.0)).max_w(px(380.0)).child(
            TextField::outlined(
                "proxies-search",
                rust_i18n::t!("proxies.search_label").into_owned(),
                &search_state,
            )
            .show_label(false)
            .leading(symbol_icon(Symbol::SEARCH))
            .clearable(true)
            .clear_label(rust_i18n::t!("proxies.clear_search").into_owned())
            .min_height(px(36.0)),
        );

        let provider_count = proxies.providers.len();
        let providers_view = cx.weak_entity();
        let mut providers_btn = Button::new(
            "proxies-providers",
            rust_i18n::t!("proxies.providers.button").into_owned(),
        )
        .size(ControlSize::Small)
        .variant(ButtonVariant::Outlined)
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

        let test_all_commands = self.commands.clone();
        let test_all_url = delay_url.clone();
        let test_all_btn = Button::new(
            "proxies-test-all",
            rust_i18n::t!("proxies.test_all").into_owned(),
        )
        .size(ControlSize::Small)
        .variant(ButtonVariant::FilledTonal)
        .leading_icon(symbol_icon(Symbol::SPEED))
        .on_activate(move |_, _| {
            test_all_commands.test_all_groups_delay(test_all_url.clone(), delay_timeout);
            test_all_commands.notify_info(rust_i18n::t!("proxies.testing_all_toast").into_owned());
        });

        let refresh_commands = self.commands.clone();
        let refresh_btn = Button::new(
            "proxies-refresh",
            rust_i18n::t!("common.refresh").into_owned(),
        )
        .size(ControlSize::Small)
        .variant(ButtonVariant::Outlined)
        .leading_icon(symbol_icon(Symbol::REFRESH))
        .on_activate(move |_, _| refresh_commands.refresh_proxies());

        root = root.child(
            div()
                .w_full()
                .px(px(16.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(search_field)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .gap(px(6.0))
                        .child(providers_btn)
                        .child(test_all_btn)
                        .child(refresh_btn),
                ),
        );

        let search_active = !self.search_query.trim().is_empty();
        let cols = compute_grid_columns(f32::from(window.viewport_size().width));
        let indexed: Vec<(usize, &ProxyGroup)> = visible_groups
            .iter()
            .filter_map(|group| {
                proxies
                    .groups
                    .iter()
                    .position(|g| std::ptr::eq(g, *group))
                    .map(|ix| (ix, *group))
            })
            .collect();
        self.sync_layout(&proxies, runtime.proxy_mode, &indexed, cols);
        let rendered_any_group = !self.layout.groups.is_empty();

        if search_active && !rendered_any_group {
            let clear_view = cx.weak_entity();
            return root.child(
                EmptyState::new(rust_i18n::t!("proxies.search_empty.title").into_owned(), "")
                    .action(
                        Button::new(
                            "proxies-clear-search",
                            rust_i18n::t!("proxies.clear_search").into_owned(),
                        )
                        .size(ControlSize::Small)
                        .variant(ButtonVariant::FilledTonal)
                        .leading_icon(symbol_icon(Symbol::CLOSE))
                        .on_activate(move |window, cx| {
                            let _ = clear_view.update(cx, |this, cx| {
                                this.clear_search(window, cx);
                            });
                        }),
                    ),
            );
        }

        let probe = ProbeSettings {
            url: delay_url,
            timeout: delay_timeout,
        };
        let list = v_virtual_list(
            cx.entity(),
            "proxies-list",
            Rc::clone(&self.row_sizes),
            move |this, range, _window, cx| {
                let layout = Rc::clone(&this.layout);
                let proxies = Arc::clone(this.store.read(cx).proxies());
                let tokens = theme_tokens(cx);
                range
                    .map(|ix| this.render_list_row(&layout, ix, &proxies, &probe, &tokens, cx))
                    .collect::<Vec<_>>()
            },
        )
        .track_scroll(&self.list_scroll)
        .pb(px(16.0));

        root.child(div().flex_1().min_h_0().w_full().child(list))
    }
}
