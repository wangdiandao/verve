//! Collapsible proxy group card renderer with compact single-row header, sort menu,
//! unfix/locate/probe actions, and adaptive multi-column node grid.

use std::collections::BTreeMap;
use std::time::Duration;

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use gpui_material::{Button, ButtonVariant, ControlSize, IconButton, Menu, MenuItem};
use gpui_material_symbols::Symbol;
use verve_core::kernel::{ProxyGroup, ProxyNode};
use verve_ui_kit::{LatencyBadge, ThemeTokens};

use crate::shell::nav::symbol_icon;

use super::ProxiesView;
use super::model::{ProxySortMode, is_group_fixed, is_group_selectable, localized_group_kind};

impl ProxiesView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_group_card(
        &self,
        group_idx: usize,
        group: &ProxyGroup,
        nodes: &BTreeMap<String, ProxyNode>,
        sorted_members: &[&String],
        cols: usize,
        search_active: bool,
        delay_url: &str,
        delay_timeout: Duration,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group_name = group.name.clone();
        let active_now = group.now.clone();
        let is_collapsed = self.is_group_collapsed(&group_name);
        let sort_mode = self.group_sort_mode(&group_name);
        let is_selectable = is_group_selectable(&group.kind);
        let fixed_node = if is_group_fixed(group) {
            group.fixed.clone()
        } else {
            None
        };

        let selected_delay = active_now
            .as_deref()
            .and_then(|name| nodes.get(name))
            .and_then(|node| node.latest_delay_ms);

        let kind_label = localized_group_kind(&group.kind);
        let count_label = if search_active {
            rust_i18n::t!(
                "proxies.group_count_filtered",
                visible = sorted_members.len(),
                total = group.all.len()
            )
            .into_owned()
        } else {
            group.all.len().to_string()
        };

        let chevron_symbol = if is_collapsed {
            Symbol::CHEVRON_RIGHT
        } else {
            Symbol::EXPAND_MORE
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
            .gap(px(8.0))
            .py(px(2.0))
            .rounded(px(8.0))
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                let _ = toggle_view.update(cx, |this, cx| {
                    this.toggle_group_collapsed(toggle_group.clone(), cx);
                });
            })
            .child(
                div()
                    .flex_none()
                    .text_color(tokens.on_surface_variant)
                    .child(symbol_icon(chevron_symbol).size(px(20.0))),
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
                        div()
                            .flex_none()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tokens.on_surface)
                            .child(group_name.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(tokens.secondary_container)
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_secondary_container)
                            .child(kind_label),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(tokens.surface_container_high)
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child(count_label),
                    )
                    .when_some(fixed_node.clone(), |row, pinned| {
                        row.child(
                            div()
                                .id(SharedString::from(format!("proxy-group-fixed-{group_idx}")))
                                .flex_none()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded_full()
                                .bg(tokens.tertiary_container)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(tokens.on_tertiary_container)
                                .child(symbol_icon(Symbol::PUSH_PIN).size(px(12.0)))
                                .child(
                                    rust_i18n::t!("proxies.fixed_badge", node = pinned.as_str())
                                        .into_owned(),
                                ),
                        )
                    })
                    .when_some(active_now.as_deref(), |row, current| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(tokens.on_surface_variant)
                                .child(current.to_owned()),
                        )
                        .child(LatencyBadge::new(selected_delay))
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
            .checked(sort_mode == mode)
            .on_activate(move |_, cx| {
                let _ = sort_view.update(cx, |this, cx| {
                    this.set_group_sort_mode(sort_group.clone(), mode, cx);
                });
            })
        })
        .collect();

        let sort_control = Menu::new(
            SharedString::from(format!("proxy-group-sort-menu-{group_idx}")),
            Button::new(
                SharedString::from(format!("proxy-group-sort-{group_idx}")),
                sort_mode.localized_label(),
            )
            .size(ControlSize::ExtraSmall)
            .variant(ButtonVariant::Text)
            .leading_icon(symbol_icon(Symbol::SORT)),
            sort_menu_items,
        );

        let locate_view = cx.weak_entity();
        let locate_group = group_name.clone();
        let locate_btn = IconButton::new(
            SharedString::from(format!("proxy-group-locate-{group_idx}")),
            rust_i18n::t!("proxies.locate_tooltip").into_owned(),
            symbol_icon(Symbol::MY_LOCATION),
        )
        .size(ControlSize::ExtraSmall)
        .disabled(active_now.is_none())
        .on_activate(move |window, cx| {
            let _ = locate_view.update(cx, |this, cx| {
                this.locate_selected_node(&locate_group, window, cx);
            });
        });

        let group_test_cmd = self.commands.clone();
        let group_test_name = group_name.clone();
        let group_test_url = delay_url.to_owned();
        let group_test_btn = IconButton::new(
            SharedString::from(format!("proxy-group-test-{group_idx}")),
            rust_i18n::t!("proxies.test_group_tooltip", group = group_name.as_str()).into_owned(),
            symbol_icon(Symbol::SPEED),
        )
        .size(ControlSize::ExtraSmall)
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
        });

        let unfix_btn = fixed_node.as_ref().map(|_| {
            let unfix_cmd = self.commands.clone();
            let unfix_group = group_name.clone();
            IconButton::new(
                SharedString::from(format!("proxy-group-unfix-{group_idx}")),
                rust_i18n::t!("proxies.unfix_tooltip", group = group_name.as_str()).into_owned(),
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
                            Err(err) => commands.notify_error(err.to_string()),
                        }
                    })
                    .detach();
            })
        });

        let header = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(header_leading)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(2.0))
                    .child(sort_control)
                    .when_some(unfix_btn, |row, btn| row.child(btn))
                    .child(locate_btn)
                    .child(group_test_btn),
            );

        let mut card = div()
            .id(SharedString::from(format!("proxy-group-{group_idx}")))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(14.0))
            .rounded(px(16.0))
            .bg(tokens.surface_container_low)
            .border_1()
            .border_color(tokens.outline_variant)
            .child(header);

        if !is_collapsed {
            let mut grid = div().flex().flex_col().gap(px(8.0)).w_full();
            for (row_idx, row_members) in sorted_members.chunks(cols).enumerate() {
                let mut row = div().w_full().flex().flex_row().gap(px(8.0));
                for (col_idx, member) in row_members.iter().enumerate() {
                    let member_idx = row_idx * cols + col_idx;
                    let is_selected = active_now.as_deref() == Some(member.as_str());
                    let is_highlighted =
                        self.highlighted_target() == Some((group_name.as_str(), member.as_str()));

                    let node_meta = nodes.get(member.as_str());
                    let protocol = node_meta
                        .map(|n| n.protocol.clone())
                        .unwrap_or_else(|| rust_i18n::t!("proxies.protocol_group").into_owned());
                    let delay = node_meta.and_then(|n| n.latest_delay_ms);
                    let udp = node_meta.is_some_and(|n| n.udp);

                    let bg = if is_selected {
                        tokens.primary_container
                    } else {
                        tokens.surface_container
                    };
                    let title_color = if is_selected {
                        tokens.on_primary_container
                    } else {
                        tokens.on_surface
                    };
                    let subtitle_color = if is_selected {
                        tokens.on_primary_container
                    } else {
                        tokens.on_surface_variant
                    };

                    let select_cmd = self.commands.clone();
                    let select_view = cx.weak_entity();
                    let select_group = group_name.clone();
                    let select_node = (*member).clone();

                    let probe_cmd = self.commands.clone();
                    let probe_node = (*member).clone();
                    let probe_url = delay_url.to_owned();

                    let protocol_text = if udp {
                        rust_i18n::t!("proxies.protocol_udp", protocol = protocol).into_owned()
                    } else {
                        protocol
                    };

                    let node_card = div()
                        .id(SharedString::from(format!(
                            "proxy-node-{group_idx}-{member_idx}"
                        )))
                        .flex_1()
                        .min_w_0()
                        .p(px(12.0))
                        .rounded(px(12.0))
                        .bg(bg)
                        .when_else(
                            is_highlighted,
                            |c| c.border_2().border_color(tokens.tertiary),
                            |c| {
                                c.border_1().border_color(if is_selected {
                                    tokens.primary
                                } else {
                                    tokens.outline_variant
                                })
                            },
                        )
                        .when(is_selectable, |c| {
                            c.cursor_pointer().on_click(move |_, _, cx| {
                                let _ = select_view.update(cx, |this, cx| {
                                    this.clear_highlight(cx);
                                });
                                select_cmd.select_proxy(select_group.clone(), select_node.clone());
                            })
                        })
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(title_color)
                                        .child((*member).clone()),
                                )
                                .child(LatencyBadge::new(delay)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(subtitle_color)
                                        .child(protocol_text),
                                )
                                .child(
                                    IconButton::new(
                                        SharedString::from(format!(
                                            "proxy-probe-{group_idx}-{member_idx}"
                                        )),
                                        rust_i18n::t!("proxies.probe_tooltip", node = *member)
                                            .into_owned(),
                                        symbol_icon(Symbol::SPEED),
                                    )
                                    .size(ControlSize::ExtraSmall)
                                    .on_activate(
                                        move |_, _| {
                                            probe_cmd.test_delay(
                                                probe_node.clone(),
                                                probe_url.clone(),
                                                delay_timeout,
                                            );
                                        },
                                    ),
                                ),
                        );

                    row = row.child(node_card);
                }

                for _ in row_members.len()..cols {
                    row = row.child(div().flex_1().min_w_0());
                }

                grid = grid.child(row);
            }
            card = card.child(grid);
        }

        card.into_any_element()
    }
}
