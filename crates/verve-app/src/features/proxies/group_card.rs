//! Row renderers for the virtualized proxies list: each proxy group renders as a borderless
//! M3 Expressive tonal surface container (`surface_container_low`, `24px` outer radius) centered
//! inside the wide editorial gallery column (`940px`), followed by fluid multi-column node tiles
//! so only rows inside the viewport are built.
//!
//! Rows read live values (selected node, pinned node, latencies, in-flight probes) from the store
//! on every frame, while arranged members come from the cached [`ProxyListLayout`].

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, Context, Div, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use gpui_material::foundation::animate;
use gpui_material::theme::MotionSpec;
use gpui_material::{
    Button, ButtonVariant, ControlSize, IconButton, Menu, MenuItem, Text, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::ProxiesSlice;
use verve_core::kernel::{ProxyDelayState, ProxyGroup, ProxyGroupKind, ProxyNode};
use verve_ui_kit::{
    AnimatedChevron, LatencyBadge, LatencyDisplayState, MorphLoader, ThemeTokens, TonalPill,
    TonalPillTone, editorial_menu_style, lerp_hsla,
};

use crate::features::profile_metrics::current_unix_secs;
use crate::shell::nav::{symbol_icon, symbol_icon_filled};

use super::ProxiesView;
use super::model::{
    ArrangedGroup, PROXY_CARD_BOTTOM_PADDING, PROXY_NODE_CARD_HEIGHT, ProxyListLayout,
    ProxyListRow, ProxySortMode, format_delay_age, is_builtin_proxy, is_delay_stale,
    is_group_clickable, is_group_fixed, localized_group_kind, resolve_group_leaf,
};

/// Wide editorial gallery column width matching `PageCanvas::new().wide()`.
pub(super) const EDITORIAL_WIDE_MAX_WIDTH: f32 = 940.0;
/// Horizontal editorial page gutter matching `PageCanvas`.
pub(super) const EDITORIAL_PAGE_PADDING_X: f32 = 28.0;
/// Inner horizontal padding inside a tonal group container.
const GROUP_PADDING_X: f32 = 20.0;
/// Outer corner radius for M3 Expressive tonal group containers.
const GROUP_OUTER_RADIUS: f32 = 24.0;

/// Resolves four-state [`LatencyDisplayState`], render-time staleness (`> 30m`, zero timers),
/// and relative-time tooltip for `node`.
fn resolve_node_delay_badge(
    node: Option<&ProxyNode>,
    now_unix: i64,
) -> (LatencyDisplayState, bool, SharedString) {
    let delay_state = node.map_or(ProxyDelayState::Untested, ProxyNode::effective_delay_state);
    let tested_at = node.and_then(|n| n.delay_tested_at_unix_secs);
    let display_state = match delay_state {
        ProxyDelayState::Untested => LatencyDisplayState::Untested,
        ProxyDelayState::Measured { delay_ms } => LatencyDisplayState::Measured(delay_ms),
        ProxyDelayState::Timeout => {
            LatencyDisplayState::Timeout(rust_i18n::t!("proxies.delay.timeout").into_owned().into())
        }
        ProxyDelayState::Error => {
            LatencyDisplayState::Error(rust_i18n::t!("proxies.delay.error").into_owned().into())
        }
    };
    let stale = delay_state.is_measured() && is_delay_stale(tested_at, now_unix);
    let tooltip: SharedString = match (delay_state, tested_at.filter(|&ts| ts > 0)) {
        (ProxyDelayState::Measured { delay_ms }, Some(ts)) => {
            let status = format!("{delay_ms} ms");
            let age = format_delay_age(ts, now_unix);
            rust_i18n::t!("proxies.delay.tooltip_with_age", status = status, age = age)
                .into_owned()
                .into()
        }
        (ProxyDelayState::Timeout, Some(ts)) => {
            let status = rust_i18n::t!("proxies.delay.timeout").into_owned();
            let age = format_delay_age(ts, now_unix);
            rust_i18n::t!("proxies.delay.tooltip_with_age", status = status, age = age)
                .into_owned()
                .into()
        }
        (ProxyDelayState::Error, Some(ts)) => {
            let status = rust_i18n::t!("proxies.delay.error").into_owned();
            let age = format_delay_age(ts, now_unix);
            rust_i18n::t!("proxies.delay.tooltip_with_age", status = status, age = age)
                .into_owned()
                .into()
        }
        _ => rust_i18n::t!("proxies.click_to_probe_tooltip")
            .into_owned()
            .into(),
    };
    (display_state, stale, tooltip)
}

/// Delay probe settings shared by every row of one frame.
#[derive(Clone)]
pub(super) struct ProbeSettings {
    pub(super) url: String,
    pub(super) timeout: Duration,
    pub(super) kernel_running: bool,
}

/// Cached frame motion specs for proxy list rows (`None` when `cx.reduce_motion()` is active).
#[derive(Clone, Copy)]
pub(super) struct RowMotion {
    pub(super) spatial: MotionSpec,
    pub(super) effects: MotionSpec,
}

fn kind_pill_tone(kind: &ProxyGroupKind) -> TonalPillTone {
    match kind {
        ProxyGroupKind::Select => TonalPillTone::Primary,
        ProxyGroupKind::UrlTest | ProxyGroupKind::Fallback | ProxyGroupKind::LoadBalance => {
            TonalPillTone::Secondary
        }
        ProxyGroupKind::Smart => TonalPillTone::Tertiary,
        _ => TonalPillTone::Neutral,
    }
}

impl ProxiesView {
    /// Renders row `ix` of `layout`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_list_row(
        &self,
        layout: &ProxyListLayout,
        ix: usize,
        proxies: &ProxiesSlice,
        probe: &ProbeSettings,
        tokens: &ThemeTokens,
        row_motion: Option<RowMotion>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = layout.rows.get(ix).copied() else {
            return div().into_any_element();
        };
        let row_wrap = div().w_full().h(px(row.height()));
        let (arranged_ix, is_header, last) = match row {
            ProxyListRow::Gap => return row_wrap.into_any_element(),
            ProxyListRow::Header { group, last } => (group, true, last),
            ProxyListRow::Nodes { group, last, .. } => (group, false, last),
        };
        let arranged = &layout.groups[arranged_ix];
        let Some(group) = proxies
            .groups
            .get(arranged.source_index)
            .filter(|g| g.name == arranged.name)
        else {
            return row_wrap.into_any_element();
        };

        let is_group_highlighted = self.highlighted_group() == Some(group.name.as_str());
        let frame_bg = if is_group_highlighted && is_header {
            tokens.secondary_container
        } else {
            tokens.surface_container_low
        };
        let header_bottom_r = if is_header {
            let target_r = if last { GROUP_OUTER_RADIUS } else { 0.0 };
            if let Some(motion) = row_motion {
                animate(
                    SharedString::from(format!("proxy-group-hdr-bot-r-{}", group.name)),
                    target_r,
                    motion.spatial,
                    window,
                    cx,
                )
                .clamp(0.0, 26.0)
            } else {
                target_r
            }
        } else {
            0.0
        };
        let frame = div()
            .size_full()
            .px(px(GROUP_PADDING_X))
            .bg(frame_bg)
            .when(is_header, |f| {
                f.rounded_t(px(GROUP_OUTER_RADIUS))
                    .py(px(10.0))
                    .when(header_bottom_r > 0.05, |f| f.rounded_b(px(header_bottom_r)))
            })
            .when(!is_header && last, |f| {
                f.rounded_b(px(GROUP_OUTER_RADIUS))
                    .pb(px(PROXY_CARD_BOTTOM_PADDING))
            });

        let content = match row {
            ProxyListRow::Nodes { start, end, .. } => self.render_node_row(
                arranged,
                group,
                start..end,
                layout.key.columns,
                proxies,
                probe,
                tokens,
                row_motion,
                frame,
                window,
                cx,
            ),
            _ => self.render_group_header(
                arranged,
                group,
                is_group_highlighted,
                proxies,
                probe,
                tokens,
                frame,
                cx,
            ),
        };

        row_wrap
            .child(
                div()
                    .w_full()
                    .max_w(px(EDITORIAL_WIDE_MAX_WIDTH))
                    .mx_auto()
                    .h_full()
                    .px(px(EDITORIAL_PAGE_PADDING_X))
                    .child(content),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_group_header(
        &self,
        arranged: &ArrangedGroup,
        group: &ProxyGroup,
        is_highlighted: bool,
        proxies: &ProxiesSlice,
        probe: &ProbeSettings,
        tokens: &ThemeTokens,
        frame: Div,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group_idx = arranged.display_index;
        let group_name = group.name.clone();
        let active_now = group.now.clone();
        let is_collapsed = self.is_group_collapsed(&group_name);
        let sort_mode = self.group_sort_mode(&group_name);
        let fixed_node = if is_group_fixed(group) {
            group.fixed.clone()
        } else {
            None
        };
        let resolved_leaf = active_now
            .as_deref()
            .and_then(|name| resolve_group_leaf(name, &proxies.groups))
            .map(str::to_owned);
        let delay_target = resolved_leaf.as_deref().or(active_now.as_deref());
        let active_is_builtin = delay_target.is_some_and(is_builtin_proxy);
        let now_unix = current_unix_secs();
        let selected_node = delay_target
            .and_then(|name| proxies.nodes.get(name))
            .or_else(|| {
                active_now
                    .as_deref()
                    .and_then(|name| proxies.nodes.get(name))
            });
        let (selected_delay_state, selected_stale, selected_tooltip) =
            resolve_node_delay_badge(selected_node, now_unix);
        let any_testing = !proxies.delay_testing.is_empty();
        let selected_testing = any_testing
            && (delay_target.is_some_and(|name| proxies.delay_testing.contains(name))
                || active_now
                    .as_deref()
                    .is_some_and(|name| proxies.delay_testing.contains(name)));
        let group_under_test = any_testing
            && group
                .all
                .iter()
                .any(|member| proxies.delay_testing.contains(member));

        let kind_label = localized_group_kind(&group.kind);
        let kind_tone = kind_pill_tone(&group.kind);
        let count_label = if !self.has_active_filters() {
            arranged.total.to_string()
        } else {
            rust_i18n::t!(
                "proxies.group_count_filtered",
                visible = arranged.members.len(),
                total = arranged.total
            )
            .into_owned()
        };
        let title_fg = if is_highlighted {
            tokens.on_secondary_container
        } else {
            tokens.on_surface
        };
        let active_fg = if is_highlighted {
            tokens.on_secondary_container
        } else {
            tokens.on_surface_variant
        };

        let toggle_view = cx.weak_entity();
        let toggle_group = group_name.clone();
        let header_leading = div()
            .id(SharedString::from(format!(
                "proxy-group-toggle-{group_idx}"
            )))
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .py(px(2.0))
            .rounded(px(12.0))
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                let _ = toggle_view.update(cx, |this, cx| {
                    this.clear_highlight(cx);
                    this.toggle_group_collapsed(toggle_group.clone(), cx);
                });
            })
            .child(
                AnimatedChevron::new(
                    SharedString::from(format!("proxy-group-chevron-{group_name}")),
                    !is_collapsed,
                )
                .size(px(20.0))
                .color(active_fg),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div().flex_shrink(1.0).min_w_0().max_w(px(220.0)).child(
                            Text::title_medium(group_name.clone())
                                .emphasized(true)
                                .truncate_to_container()
                                .color_override(title_fg),
                        ),
                    )
                    .child(TonalPill::new(kind_label).tone(kind_tone))
                    .child(TonalPill::new(count_label).tone(TonalPillTone::Neutral))
                    .when_some(fixed_node.clone(), |row, pinned| {
                        row.child(
                            div()
                                .id(SharedString::from(format!("proxy-group-fixed-{group_idx}")))
                                .flex_none()
                                .child(
                                    TonalPill::new(
                                        rust_i18n::t!(
                                            "proxies.fixed_badge",
                                            node = pinned.as_str()
                                        )
                                        .into_owned(),
                                    )
                                    .tone(TonalPillTone::Secondary)
                                    .leading_icon(
                                        symbol_icon_filled(Symbol::PUSH_PIN).size(px(13.0)),
                                    ),
                                ),
                        )
                    })
                    .when_some(active_now.as_deref(), |row, current| {
                        let active_display = match resolved_leaf.as_deref() {
                            Some(leaf) if leaf != current => format!("{current} → {leaf}"),
                            _ => current.to_owned(),
                        };
                        let status_badge: Option<AnyElement> = if active_is_builtin {
                            None
                        } else if selected_testing {
                            Some(
                                MorphLoader::new(
                                    ("proxy-group-active-loader", group_idx),
                                    rust_i18n::t!(
                                        "proxies.probe_tooltip",
                                        node = delay_target.unwrap_or(current)
                                    )
                                    .into_owned(),
                                )
                                .size(px(18.0))
                                .into_any_element(),
                            )
                        } else {
                            Some(
                                LatencyBadge::new(None)
                                    .state(selected_delay_state)
                                    .stale(selected_stale)
                                    .tooltip(selected_tooltip)
                                    .id(SharedString::from(format!(
                                        "proxy-group-active-latency-{group_idx}"
                                    )))
                                    .into_any_element(),
                            )
                        };
                        row.child(
                            div().flex_1().min_w_0().child(
                                Text::body_medium(active_display)
                                    .emphasized(true)
                                    .truncate_to_container()
                                    .color_override(active_fg),
                            ),
                        )
                        .when_some(status_badge, |r, badge| r.child(badge))
                    }),
            );

        let sort_menu_items: Vec<MenuItem> = [
            ProxySortMode::Default,
            ProxySortMode::Latency,
            ProxySortMode::Name,
        ]
        .into_iter()
        .map(|mode| {
            let sort_view = cx.weak_entity();
            let sort_group = group_name.clone();
            MenuItem::new(
                format!("proxy-group-sort-{group_idx}-{}", mode.id_str()),
                mode.localized_label(),
            )
            .radio(sort_mode == mode)
            .on_activate(move |_, cx| {
                let _ = sort_view.update(cx, |this, cx| {
                    this.set_group_sort_mode(sort_group.clone(), mode, cx);
                });
            })
        })
        .collect();

        let sort_label = sort_mode.localized_label();
        let sort_control = Menu::new(
            SharedString::from(format!("proxy-group-sort-menu-{group_idx}")),
            Button::new(
                SharedString::from(format!("proxy-group-sort-{group_idx}")),
                sort_label.clone(),
            )
            .size(ControlSize::ExtraSmall)
            .variant(ButtonVariant::Text)
            .leading_icon(symbol_icon(Symbol::SORT)),
            sort_menu_items,
        )
        .accessible_label(sort_label)
        .appearance(editorial_menu_style());

        let locate_view = cx.weak_entity();
        let locate_group = group_name.clone();
        let locate_tooltip = rust_i18n::t!("proxies.locate_tooltip").into_owned();
        let locate_btn = Tooltip::plain(
            SharedString::from(format!("proxy-group-locate-{group_idx}-tip")),
            IconButton::new(
                SharedString::from(format!("proxy-group-locate-{group_idx}")),
                locate_tooltip.clone(),
                symbol_icon(Symbol::MY_LOCATION),
            )
            .size(ControlSize::ExtraSmall)
            .disabled(active_now.is_none())
            .on_activate(move |window, cx| {
                let _ = locate_view.update(cx, |this, cx| {
                    this.locate_selected_node(&locate_group, window, cx);
                });
            }),
            locate_tooltip,
        );

        let details_view = cx.weak_entity();
        let details_name = group_name.clone();
        let details_label =
            rust_i18n::t!("proxies.details.title", group = group_name.as_str()).into_owned();
        let details = Tooltip::plain(
            SharedString::from(format!("proxy-group-details-{group_idx}-tip")),
            IconButton::new(
                SharedString::from(format!("proxy-group-details-{group_idx}")),
                details_label.clone(),
                symbol_icon(Symbol::INFO),
            )
            .size(ControlSize::ExtraSmall)
            .on_activate(move |window, cx| {
                let _ = details_view.update(cx, |this, cx| {
                    this.open_group_details(&details_name, window, cx)
                });
            }),
            details_label,
        );
        let group_test_cmd = self.commands.clone();
        let group_test_name = group_name.clone();
        let group_test_url = probe.url.clone();
        let delay_timeout = probe.timeout;
        let test_tooltip =
            rust_i18n::t!("proxies.test_group_tooltip", group = group_name.as_str()).into_owned();
        let group_test_btn = Tooltip::plain(
            SharedString::from(format!("proxy-group-test-{group_idx}-tip")),
            IconButton::tonal(
                SharedString::from(format!("proxy-group-test-{group_idx}")),
                test_tooltip.clone(),
                symbol_icon(Symbol::SPEED),
            )
            .size(ControlSize::ExtraSmall)
            .disabled(!probe.kernel_running)
            .loading(group_under_test)
            .on_activate(move |_, _| {
                group_test_cmd.test_group_delay(
                    group_test_name.clone(),
                    group_test_url.clone(),
                    delay_timeout,
                );
                group_test_cmd.notify_info(
                    rust_i18n::t!(
                        "proxies.testing_group_toast",
                        group = group_test_name.as_str()
                    )
                    .into_owned(),
                );
            }),
            test_tooltip,
        );

        let unfix_btn = fixed_node.as_ref().map(|_| {
            let unfix_cmd = self.commands.clone();
            let unfix_group = group_name.clone();
            let unfix_tooltip =
                rust_i18n::t!("proxies.unfix_tooltip", group = group_name.as_str()).into_owned();
            Tooltip::plain(
                SharedString::from(format!("proxy-group-unfix-{group_idx}-tip")),
                IconButton::tonal(
                    SharedString::from(format!("proxy-group-unfix-{group_idx}")),
                    unfix_tooltip.clone(),
                    symbol_icon(Symbol::UNDO),
                )
                .size(ControlSize::ExtraSmall)
                .on_activate(move |window, cx| {
                    // Only confirm once the kernel actually cleared the pin.
                    let commands = unfix_cmd.clone();
                    let group = unfix_group.clone();
                    window
                        .spawn(cx, async move |_| {
                            match commands.request_unfix_proxy(group.clone()).await {
                                Ok(()) => commands.notify_info(
                                    rust_i18n::t!("proxies.unfix_toast", group = group.as_str())
                                        .into_owned(),
                                ),
                                Err(err) => commands.notify_core_error(&err),
                            }
                        })
                        .detach();
                }),
                unfix_tooltip,
            )
        });

        frame
            .id(SharedString::from(format!("proxy-group-{group_idx}")))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(header_leading)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(4.0))
                    .child(details)
                    .child(sort_control)
                    .when_some(unfix_btn, |row, btn| row.child(btn))
                    .child(locate_btn)
                    .child(group_test_btn),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_node_row(
        &self,
        arranged: &ArrangedGroup,
        group: &ProxyGroup,
        range: std::ops::Range<usize>,
        cols: usize,
        proxies: &ProxiesSlice,
        probe: &ProbeSettings,
        tokens: &ThemeTokens,
        tile_motion: Option<RowMotion>,
        frame: Div,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group_idx = arranged.display_index;
        let group_name = &group.name;
        let active_now = group.now.as_deref();
        let is_clickable = is_group_clickable(&group.kind);
        let highlighted = self.highlighted_target();
        let delay_timeout = probe.timeout;
        let kernel_running = probe.kernel_running;
        let group_test_url: Arc<str> = Arc::from(group.effective_test_url(&probe.url));
        let any_testing = !proxies.delay_testing.is_empty();
        let mut protocol_group_label: Option<SharedString> = None;

        let mut row = div().w_full().flex().flex_row().gap(px(10.0));
        let shown = range.len();
        for member_idx in range {
            let member = &arranged.members[member_idx];
            let is_selected = active_now == Some(member.as_str());
            let is_highlighted = highlighted == Some((group_name.as_str(), member.as_str()));

            let member_is_nested_group = proxies.groups.iter().any(|g| g.name == *member);
            let nested_leaf = member_is_nested_group
                .then(|| resolve_group_leaf(member.as_str(), &proxies.groups))
                .flatten()
                .filter(|&leaf| leaf != member.as_str());
            let effective_node_name = nested_leaf.unwrap_or(member.as_str());
            let member_is_builtin =
                is_builtin_proxy(member.as_str()) || is_builtin_proxy(effective_node_name);

            let node_meta = proxies
                .nodes
                .get(member.as_str())
                .or_else(|| nested_leaf.and_then(|leaf| proxies.nodes.get(leaf)));
            let protocol: SharedString = if member_is_nested_group {
                protocol_group_label
                    .get_or_insert_with(|| {
                        SharedString::from(rust_i18n::t!("proxies.protocol_group").into_owned())
                    })
                    .clone()
            } else {
                match node_meta {
                    Some(n) => SharedString::from(n.protocol.clone()),
                    None => protocol_group_label
                        .get_or_insert_with(|| {
                            SharedString::from(rust_i18n::t!("proxies.protocol_group").into_owned())
                        })
                        .clone(),
                }
            };
            let now_unix = current_unix_secs();
            let delay_node = proxies
                .nodes
                .get(effective_node_name)
                .or_else(|| proxies.nodes.get(member.as_str()));
            let (delay_display_state, delay_stale, probe_tooltip) =
                resolve_node_delay_badge(delay_node, now_unix);
            let testing = any_testing
                && (proxies.delay_testing.contains(member.as_str())
                    || nested_leaf.is_some_and(|leaf| proxies.delay_testing.contains(leaf)));
            let udp = node_meta.is_some_and(|n| n.udp);
            let dialer_proxy = node_meta
                .and_then(|n| n.dialer_proxy.as_deref())
                .filter(|d| !d.trim().is_empty());

            let anim_slot = if tile_motion.is_some() {
                self.node_anim_slots.borrow_mut().slot_for(
                    group_name.as_str(),
                    member.as_str(),
                    is_selected || is_highlighted,
                )
            } else {
                None
            };

            let (sel_t, hi_t) = match (tile_motion, anim_slot) {
                (Some(motion), Some(slot)) => {
                    let sel_t = animate(
                        ("proxy-node-sel", slot),
                        if is_selected { 1.0 } else { 0.0 },
                        motion.effects,
                        window,
                        cx,
                    )
                    .clamp(0.0, 1.0);
                    let hi_t = animate(
                        ("proxy-node-hi", slot),
                        if is_highlighted { 1.0 } else { 0.0 },
                        motion.effects,
                        window,
                        cx,
                    )
                    .clamp(0.0, 1.0);
                    (sel_t, hi_t)
                }
                _ => (
                    if is_selected { 1.0 } else { 0.0 },
                    if is_highlighted { 1.0 } else { 0.0 },
                ),
            };

            let bg = lerp_hsla(
                lerp_hsla(tokens.surface_container, tokens.primary_container, sel_t),
                tokens.secondary_container,
                hi_t,
            );
            let orb_bg = lerp_hsla(
                lerp_hsla(tokens.surface_container_highest, tokens.primary, sel_t),
                tokens.secondary,
                hi_t,
            );
            let orb_fg = lerp_hsla(
                lerp_hsla(tokens.on_surface_variant, tokens.on_primary, sel_t),
                tokens.on_secondary,
                hi_t,
            );
            let title_color = lerp_hsla(
                lerp_hsla(tokens.on_surface, tokens.on_primary_container, sel_t),
                tokens.on_secondary_container,
                hi_t,
            );
            let (hover_bg, chip_bg, chip_fg) = if is_highlighted {
                (
                    tokens.secondary_container,
                    tokens.surface_container_low,
                    tokens.on_surface,
                )
            } else if is_selected {
                (
                    tokens.primary_container,
                    tokens.surface_container_low,
                    tokens.on_surface,
                )
            } else {
                (
                    tokens.surface_container_high,
                    tokens.surface_container_highest,
                    tokens.on_surface_variant,
                )
            };

            let target_radius = if is_selected || is_highlighted {
                20.0_f32
            } else {
                16.0_f32
            };
            let tile_radius = px(match (tile_motion, anim_slot) {
                (Some(motion), Some(slot)) => animate(
                    ("proxy-node-r", slot),
                    target_radius,
                    motion.spatial,
                    window,
                    cx,
                )
                .clamp(12.0, 24.0),
                _ => target_radius,
            });

            let probe_cmd = self.commands.clone();
            let probe_node = effective_node_name.to_owned();
            let probe_url = Arc::clone(&group_test_url);

            let orb_icon = if is_selected {
                symbol_icon_filled(Symbol::CHECK).size(px(14.0))
            } else {
                symbol_icon(Symbol::BOLT).size(px(13.0))
            };

            let latency_slot: Option<AnyElement> = (!member_is_builtin).then(|| {
                let mut badge = LatencyBadge::new(None)
                    .state(delay_display_state)
                    .stale(delay_stale)
                    .id(SharedString::from(format!(
                        "proxy-probe-{group_idx}-{member_idx}"
                    )))
                    .testing(testing)
                    .disabled(testing || !kernel_running)
                    .tooltip(probe_tooltip);
                if kernel_running {
                    badge = badge.on_click(move |_, _| {
                        probe_cmd.test_delay(
                            probe_node.clone(),
                            probe_url.as_ref().to_owned(),
                            delay_timeout,
                        );
                    });
                }
                badge.into_any_element()
            });

            let mut meta_chips = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded_full()
                        .bg(chip_bg)
                        .child(
                            Text::label_medium(protocol)
                                .emphasized(true)
                                .color_override(chip_fg),
                        ),
                );
            if let Some(dialer) = dialer_proxy {
                let dialer_id =
                    SharedString::from(format!("proxy-dialer-{group_idx}-{member_idx}"));
                let dialer_tip =
                    rust_i18n::t!("proxies.dialer_proxy_tooltip", dialer = dialer).into_owned();
                let dialer_pill = div()
                    .id(dialer_id.clone())
                    .flex_shrink(1.0)
                    .min_w_0()
                    .max_w(px(120.0))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded_full()
                    .bg(tokens.tertiary_container)
                    .text_color(tokens.on_tertiary_container)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(3.0))
                    .child(symbol_icon(Symbol::LINK).size(px(12.0)))
                    .child(
                        Text::label_medium(dialer.to_owned())
                            .emphasized(true)
                            .truncate_to_container()
                            .color_override(tokens.on_tertiary_container),
                    );
                #[cfg(any(test, feature = "test-support"))]
                let dialer_pill = {
                    use gpui_base::TestSupportExt as _;
                    dialer_pill.test_support()
                };
                meta_chips = meta_chips.child(Tooltip::plain(
                    (gpui::ElementId::from(dialer_id), "tip"),
                    dialer_pill,
                    dialer_tip,
                ));
            }
            if let Some(leaf) = nested_leaf {
                meta_chips = meta_chips.child(
                    div()
                        .flex_shrink(1.0)
                        .min_w_0()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded_full()
                        .bg(tokens.tertiary_container)
                        .child(
                            Text::label_medium(leaf.to_owned())
                                .emphasized(true)
                                .truncate_to_container()
                                .color_override(tokens.on_tertiary_container),
                        ),
                );
            }
            if udp {
                let (udp_bg, udp_fg) = (tokens.secondary_container, tokens.on_secondary_container);
                meta_chips = meta_chips.child(
                    div()
                        .flex_none()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded_full()
                        .bg(udp_bg)
                        .child(
                            Text::label_medium("UDP")
                                .emphasized(true)
                                .color_override(udp_fg),
                        ),
                );
            }

            let node_card = div()
                .id(SharedString::from(format!(
                    "proxy-node-{group_idx}-{member_idx}"
                )))
                .flex_1()
                .min_w_0()
                .h(px(PROXY_NODE_CARD_HEIGHT))
                .px(px(14.0))
                .py(px(10.0))
                .rounded(tile_radius)
                .bg(bg)
                .when(is_clickable, |c| {
                    let select_cmd = self.commands.clone();
                    let select_view = cx.weak_entity();
                    let select_group = group_name.clone();
                    let select_node = member.clone();
                    c.cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(move |_, _, cx| {
                            let _ = select_view.update(cx, |this, cx| {
                                this.clear_highlight(cx);
                            });
                            select_cmd.select_proxy(select_group.clone(), select_node.clone());
                        })
                })
                .flex()
                .flex_col()
                .justify_between()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .size(px(24.0))
                                        .flex_none()
                                        .rounded_full()
                                        .bg(orb_bg)
                                        .text_color(orb_fg)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(orb_icon),
                                )
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Text::title_small(member.clone())
                                            .emphasized(true)
                                            .truncate_to_container()
                                            .color_override(title_color),
                                    ),
                                ),
                        )
                        .when_some(latency_slot, |r, slot| r.child(slot)),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .child(meta_chips),
                );
            row = row.child(node_card);
        }
        for _ in shown..cols {
            row = row.child(div().flex_1().min_w_0());
        }
        frame.child(row).into_any_element()
    }
}
