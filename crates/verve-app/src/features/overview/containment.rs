//! Overview M3 Expressive Segmented Containment List (`24px` outer / `4px` inner corners):
//! - Row 1: Active Profile with source badge, quick switcher `Menu`, usage/expiry metrics,
//!   `WavyQuotaBar`, and single-click refresh button (`MorphLoader` while updating).
//! - Row 2: Active Exit Node respecting `Rule` / `Global` / `Direct`, with `LatencyBadge`,
//!   single-click latency probe (`MorphLoader` while probing), and expandable inline node selector.

use std::time::Duration;

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    div, prelude::FluentBuilder, px,
};
use gpui_material::theme::ColorRole;
use gpui_material::{
    Button, ButtonVariant, Chip, ControlSize, IconButton, Menu, MenuItem, SemanticTone, Text,
    Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{DEFAULT_DELAY_TEST_URL, ProfileSource};
use verve_core::kernel::{ProxyGroupKind, ProxyMode};
use verve_ui_kit::{
    LatencyBadge, MorphLoader, SegmentedGroup, SegmentedRow, TonalPill, TonalPillTone,
    WavyQuotaBar, editorial_menu_style, format_bytes, theme_tokens,
};

use crate::features::profile_metrics::{
    ProfileExpiryStatus, compute_quota_summary, resolve_profile_expiry,
};
use crate::shell::nav::{RouteId, symbol_icon, symbol_icon_filled};

use super::{
    DEFAULT_DELAY_TIMEOUT, OverviewSnapshot, OverviewView, select_primary_proxy_group,
    style_editorial_chip,
};

const MAX_INLINE_QUICK_NODES: usize = 24;

impl OverviewView {
    pub(super) fn render_containment_list(
        &self,
        snapshot: &OverviewSnapshot<'_>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let profile_row = self.render_profile_row(snapshot, cx);
        let outbound_row = self.render_outbound_row(snapshot, cx);

        SegmentedGroup::new().row(profile_row).row(outbound_row)
    }

    fn render_profile_row(
        &self,
        snapshot: &OverviewSnapshot<'_>,
        cx: &mut Context<Self>,
    ) -> SegmentedRow {
        let runtime = snapshot.runtime;
        let profiles = snapshot.profiles;
        let now_unix_secs = snapshot.now_unix_secs;
        let tokens = theme_tokens(cx);

        if profiles.profiles.is_empty() {
            let empty_shell = self.shell.clone();
            return SegmentedRow::new()
                .id("overview-profile-row")
                .padding_x(px(18.0))
                .padding_y(px(8.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(12.0))
                                .text_color(tokens.on_surface_variant)
                                .child(symbol_icon(Symbol::DESCRIPTION).size(px(20.0)))
                                .child(
                                    Text::title_medium(
                                        rust_i18n::t!("overview.profile_card.empty_title")
                                            .into_owned(),
                                    )
                                    .emphasized(true)
                                    .color(ColorRole::OnSurface),
                                ),
                        )
                        .child(
                            Button::tonal(
                                "overview-go-profiles",
                                rust_i18n::t!("overview.profile_card.open_profiles").into_owned(),
                            )
                            .size(ControlSize::ExtraSmall)
                            .on_activate(move |window, cx| {
                                empty_shell.navigate(RouteId::Profiles, window, cx);
                            }),
                        ),
                );
        }

        let active_id = runtime
            .active_profile_id
            .as_ref()
            .or(profiles.active_profile_id.as_ref());
        let active_entry =
            active_id.and_then(|id| profiles.profiles.iter().find(|entry| &entry.id == id));

        let current_profile_label = active_entry
            .map(|entry| entry.name.clone())
            .or_else(|| runtime.active_profile_name.clone())
            .unwrap_or_else(|| {
                rust_i18n::t!("overview.profile_card.select_placeholder").into_owned()
            });

        let source_pill = active_entry.map(|entry| match entry.source {
            ProfileSource::Remote { .. } => {
                TonalPill::new(rust_i18n::t!("profiles.source_remote_pill").into_owned())
                    .tone(TonalPillTone::Primary)
            }
            ProfileSource::Local => {
                TonalPill::new(rust_i18n::t!("profiles.source_local_pill").into_owned())
                    .tone(TonalPillTone::Neutral)
            }
        });

        let profile_menu_items: Vec<MenuItem> = profiles
            .profiles
            .iter()
            .map(|entry| {
                let is_active = active_id.is_some_and(|id| id == &entry.id);
                let activate_commands = self.commands.clone();
                let target_id = entry.id.clone();
                MenuItem::new(
                    format!("overview-profile-opt-{}", entry.id),
                    entry.name.clone(),
                )
                .checked(is_active)
                .on_activate(move |_, _| {
                    activate_commands.activate_profile(target_id.clone());
                })
            })
            .collect();

        let profile_switcher = Menu::new(
            "overview-profile-switcher",
            Button::text("overview-profile-switcher-trigger", current_profile_label)
                .size(ControlSize::ExtraSmall)
                .trailing_icon(symbol_icon(Symbol::ARROW_DROP_DOWN)),
            profile_menu_items,
        )
        .appearance(editorial_menu_style());

        let remote_refresh_btn = active_entry.and_then(|entry| {
            matches!(entry.source, ProfileSource::Remote { .. }).then(|| {
                let is_refreshing = self.is_profile_refreshing_in_slice(&entry.id, profiles);
                let weak_refresh = cx.weak_entity();
                let refresh_id = entry.id.clone();
                let label = if is_refreshing {
                    rust_i18n::t!("overview.profile_card.refreshing_tooltip").into_owned()
                } else {
                    rust_i18n::t!("overview.profile_card.refresh_tooltip").into_owned()
                };
                let icon = if is_refreshing {
                    MorphLoader::new("overview-profile-refresh-loader", label.clone())
                        .size(px(16.0))
                        .into_any_element()
                } else {
                    symbol_icon(Symbol::REFRESH).into_any_element()
                };
                let btn = IconButton::tonal("overview-profile-refresh", label.clone(), icon)
                    .size(ControlSize::ExtraSmall)
                    .disabled(is_refreshing)
                    .on_activate(move |window, cx| {
                        let _ = weak_refresh.update(cx, |this, cx| {
                            this.refresh_profile(refresh_id.clone(), window, cx);
                        });
                    });
                Tooltip::plain("overview-profile-refresh-tooltip", btn, label)
            })
        });

        let manage_shell = self.shell.clone();
        let manage_label = rust_i18n::t!("overview.profile_card.manage").into_owned();
        let manage_btn = Tooltip::plain(
            "overview-open-profiles-tooltip",
            IconButton::standard(
                "overview-open-profiles",
                manage_label.clone(),
                symbol_icon(Symbol::OPEN_IN_NEW),
            )
            .size(ControlSize::ExtraSmall)
            .on_activate(move |window, cx| {
                manage_shell.navigate(RouteId::Profiles, window, cx);
            }),
            manage_label,
        );

        let usage_info = active_id
            .and_then(|id| profiles.usages.get(id))
            .map(|usage| {
                let quota = compute_quota_summary(usage);
                let expiry = resolve_profile_expiry(usage.expire_unix_secs, now_unix_secs);

                let quota_label = match (quota.total_bytes, quota.percent) {
                    (Some(total), Some(percent)) if total > 0 => rust_i18n::t!(
                        "overview.profile_card.quota_used_total",
                        used = format_bytes(quota.used_bytes),
                        total = format_bytes(total),
                        percent = percent
                    )
                    .into_owned(),
                    _ => rust_i18n::t!(
                        "overview.profile_card.usage",
                        down = format_bytes(usage.download_bytes),
                        up = format_bytes(usage.upload_bytes)
                    )
                    .into_owned(),
                };

                let (expiry_label, expiry_tone) = match expiry {
                    ProfileExpiryStatus::Never => (
                        rust_i18n::t!("common.never").into_owned(),
                        TonalPillTone::Neutral,
                    ),
                    ProfileExpiryStatus::Valid(date) => (
                        rust_i18n::t!("overview.profile_card.expires_on", date = date).into_owned(),
                        TonalPillTone::Neutral,
                    ),
                    ProfileExpiryStatus::Expired(date) => (
                        format!("{} · {date}", rust_i18n::t!("common.expired")),
                        TonalPillTone::Error,
                    ),
                };

                let progress_tone = match quota.progress {
                    Some(p) if p >= 0.9 => SemanticTone::Danger,
                    Some(p) if p >= 0.75 => SemanticTone::Warning,
                    _ => SemanticTone::Default,
                };

                (
                    quota_label,
                    expiry_label,
                    expiry_tone,
                    quota.progress,
                    progress_tone,
                )
            });

        let right_actions = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .when_some(remote_refresh_btn, |row, btn| row.child(btn))
            .child(manage_btn);

        let quota_footer = usage_info.map(
            |(quota_label, expiry_label, expiry_tone, progress, progress_tone)| {
                let wavy_bar = progress.map(|value| {
                    WavyQuotaBar::new(
                        "overview-profile-quota-progress",
                        rust_i18n::t!("overview.profile_card.quota_progress_label").into_owned(),
                    )
                    .value(value)
                    .tone(progress_tone)
                });
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .when_some(wavy_bar, |row, bar| {
                        row.child(div().flex_1().min_w(px(160.0)).child(bar))
                    })
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Text::label_medium(quota_label)
                                    .emphasized(true)
                                    .color(ColorRole::OnSurfaceVariant),
                            )
                            .child(TonalPill::new(expiry_label).tone(expiry_tone)),
                    )
            },
        );

        let header = div()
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
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_none()
                            .text_color(tokens.primary)
                            .child(symbol_icon_filled(Symbol::DESCRIPTION).size(px(20.0))),
                    )
                    .child(profile_switcher)
                    .when_some(source_pill, |row, pill| row.child(pill)),
            )
            .child(right_actions);

        SegmentedRow::new()
            .id("overview-profile-row")
            .padding_x(px(18.0))
            .padding_y(px(8.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(header)
                    .when_some(quota_footer, |col, footer| col.child(footer)),
            )
    }

    fn render_outbound_row(
        &self,
        snapshot: &OverviewSnapshot<'_>,
        cx: &mut Context<Self>,
    ) -> SegmentedRow {
        let runtime = snapshot.runtime;
        let proxies = snapshot.proxies;
        let settings = snapshot.settings;
        let tokens = theme_tokens(cx);

        if runtime.proxy_mode == ProxyMode::Direct {
            let rule_commands = self.commands.clone();
            return SegmentedRow::new()
                .id("overview-outbound-row")
                .padding_x(px(18.0))
                .padding_y(px(8.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(12.0))
                                .text_color(tokens.on_surface_variant)
                                .child(symbol_icon(Symbol::PUBLIC).size(px(20.0)))
                                .child(
                                    Text::title_medium(
                                        rust_i18n::t!("overview.outbound.direct_mode").into_owned(),
                                    )
                                    .emphasized(true)
                                    .color(ColorRole::OnSurface),
                                ),
                        )
                        .child(
                            Button::tonal(
                                "overview-direct-switch-rule",
                                rust_i18n::t!("safety.global_direct.switch_rule").into_owned(),
                            )
                            .size(ControlSize::ExtraSmall)
                            .on_activate(move |_, _| {
                                rule_commands.set_proxy_mode(ProxyMode::Rule);
                            }),
                        ),
                );
        }

        let primary_group = select_primary_proxy_group(&proxies.groups, runtime.proxy_mode);
        let Some(group) = primary_group else {
            return if runtime.kernel_running {
                let proxies_shell = self.shell.clone();
                SegmentedRow::new()
                    .id("overview-outbound-row")
                    .padding_x(px(18.0))
                    .padding_y(px(8.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(12.0))
                                    .text_color(tokens.on_surface_variant)
                                    .child(symbol_icon(Symbol::PUBLIC).size(px(20.0)))
                                    .child(
                                        Text::title_medium(
                                            rust_i18n::t!("overview.outbound.empty_running")
                                                .into_owned(),
                                        )
                                        .emphasized(true)
                                        .color(ColorRole::OnSurface),
                                    ),
                            )
                            .child(
                                Button::tonal(
                                    "overview-open-proxies",
                                    rust_i18n::t!("overview.outbound.all_proxies").into_owned(),
                                )
                                .size(ControlSize::ExtraSmall)
                                .on_activate(move |window, cx| {
                                    proxies_shell.navigate(RouteId::Proxies, window, cx);
                                }),
                            ),
                    )
            } else {
                let start_view = cx.weak_entity();
                SegmentedRow::new()
                    .id("overview-outbound-row")
                    .padding_x(px(18.0))
                    .padding_y(px(8.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(12.0))
                                    .text_color(tokens.on_surface_variant)
                                    .child(symbol_icon(Symbol::PUBLIC).size(px(20.0)))
                                    .child(
                                        Text::title_medium(
                                            rust_i18n::t!("overview.outbound.empty_running")
                                                .into_owned(),
                                        )
                                        .emphasized(true)
                                        .color(ColorRole::OnSurface),
                                    ),
                            )
                            .child(
                                Button::new(
                                    "overview-outbound-start-kernel",
                                    rust_i18n::t!("overview.start_kernel").into_owned(),
                                )
                                .size(ControlSize::ExtraSmall)
                                .variant(ButtonVariant::FilledTonal)
                                .leading_icon(symbol_icon(Symbol::PLAY_ARROW))
                                .disabled(self.is_kernel_lifecycle_busy())
                                .on_activate(move |window, cx| {
                                    let _ = start_view.update(cx, |this, cx| {
                                        this.toggle_kernel_power(window, cx);
                                    });
                                }),
                            ),
                    )
            };
        };

        let group_name = group.name.clone();
        let current_now = group.now.clone();
        let current_display = current_now.clone().unwrap_or_else(|| "--".to_owned());
        let current_meta = current_now
            .as_ref()
            .and_then(|node| proxies.nodes.get(node));
        let current_delay = current_meta.and_then(|meta| meta.latest_delay_ms);
        let current_proto = current_meta
            .map(|meta| meta.protocol.trim())
            .filter(|proto| !proto.is_empty())
            .map(str::to_owned);

        let current_testing = current_now
            .as_ref()
            .is_some_and(|node| proxies.delay_testing.contains(node));

        let default_delay_url = settings.syncable.default_delay_test_url.trim();
        let delay_url = group
            .effective_test_url(if default_delay_url.is_empty() {
                DEFAULT_DELAY_TEST_URL
            } else {
                default_delay_url
            })
            .to_owned();
        let delay_timeout = if settings.syncable.default_delay_test_timeout_ms > 0 {
            Duration::from_millis(settings.syncable.default_delay_test_timeout_ms)
        } else {
            DEFAULT_DELAY_TIMEOUT
        };

        let probe_commands = self.commands.clone();
        let probe_target = current_now.clone();
        let probe_tooltip = rust_i18n::t!(
            "overview.outbound.probe_tooltip",
            node = current_display.as_str()
        )
        .into_owned();
        let probe_icon = if current_testing {
            MorphLoader::new("overview-outbound-probe-loader", probe_tooltip.clone())
                .size(px(18.0))
                .into_any_element()
        } else {
            symbol_icon(Symbol::SPEED).into_any_element()
        };
        let probe_btn = Tooltip::plain(
            "overview-outbound-probe-tooltip",
            IconButton::tonal("overview-outbound-probe", probe_tooltip.clone(), probe_icon)
                .size(ControlSize::ExtraSmall)
                .disabled(probe_target.is_none() || !runtime.kernel_running || current_testing)
                .on_activate(move |_, _| {
                    if let Some(node) = probe_target.as_ref() {
                        probe_commands.test_delay(node.clone(), delay_url.clone(), delay_timeout);
                    }
                }),
            probe_tooltip,
        );

        let can_select =
            runtime.kernel_running && group.kind == ProxyGroupKind::Select && !group.all.is_empty();
        let is_expanded = self.outbound_expanded && can_select;

        let expand_view = cx.weak_entity();
        let expand_label = rust_i18n::t!("overview.outbound.selector_label").into_owned();
        let expand_btn = Tooltip::plain(
            "overview-outbound-expand-tooltip",
            IconButton::standard(
                "overview-outbound-expand",
                expand_label.clone(),
                symbol_icon(if is_expanded {
                    Symbol::EXPAND_LESS
                } else {
                    Symbol::EXPAND_MORE
                }),
            )
            .size(ControlSize::ExtraSmall)
            .disabled(!can_select)
            .on_activate(move |_, cx| {
                let _ = expand_view.update(cx, |this, cx| {
                    this.toggle_outbound_expanded(cx);
                });
            }),
            expand_label,
        );

        let proxies_shell = self.shell.clone();
        let all_proxies_label = rust_i18n::t!("overview.outbound.all_proxies").into_owned();
        let all_proxies_btn = Tooltip::plain(
            "overview-open-proxies-tooltip",
            IconButton::standard(
                "overview-open-proxies",
                all_proxies_label.clone(),
                symbol_icon(Symbol::OPEN_IN_NEW),
            )
            .size(ControlSize::ExtraSmall)
            .on_activate(move |window, cx| {
                proxies_shell.navigate(RouteId::Proxies, window, cx);
            }),
            all_proxies_label,
        );

        let title_view = cx.weak_entity();
        let header = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .id("overview-outbound-toggle-area")
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.0))
                    .when(can_select, |el| {
                        el.cursor_pointer().on_click(move |_, _, cx| {
                            let _ = title_view.update(cx, |this, cx| {
                                this.toggle_outbound_expanded(cx);
                            });
                        })
                    })
                    .child(
                        div()
                            .flex_none()
                            .text_color(tokens.primary)
                            .child(symbol_icon_filled(Symbol::PUBLIC).size(px(20.0))),
                    )
                    .child(
                        Text::title_medium(current_display)
                            .emphasized(true)
                            .color(ColorRole::OnSurface),
                    )
                    .child(TonalPill::new(group.name.clone()).tone(TonalPillTone::Secondary))
                    .when_some(current_proto, |row, proto| {
                        row.child(TonalPill::new(proto).tone(TonalPillTone::Neutral))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(LatencyBadge::new(current_delay).testing(current_testing))
                    .child(probe_btn)
                    .child(expand_btn)
                    .child(all_proxies_btn),
            );

        let quick_switch_panel = is_expanded.then(|| {
            let mut chips = div()
                .w_full()
                .pt(px(12.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0));

            for (idx, member) in group.all.iter().take(MAX_INLINE_QUICK_NODES).enumerate() {
                let is_selected = current_now.as_deref() == Some(member.as_str());
                let delay = proxies.nodes.get(member).and_then(|n| n.latest_delay_ms);
                let chip_label = match delay {
                    Some(ms) => format!("{member} · {ms} ms"),
                    None => member.clone(),
                };
                let select_commands = self.commands.clone();
                let target_group = group_name.clone();
                let target_node = member.clone();

                chips = chips.child(
                    style_editorial_chip(
                        Chip::filter(format!("overview-outbound-opt-{idx}"), chip_label),
                        &tokens,
                        tokens.surface_container_high,
                    )
                    .selected(is_selected)
                    .on_change(move |_, _, _| {
                        select_commands.select_proxy(target_group.clone(), target_node.clone());
                    }),
                );
            }

            if group.all.len() > MAX_INLINE_QUICK_NODES {
                let more_shell = self.shell.clone();
                chips = chips.child(
                    Button::text(
                        "overview-outbound-more",
                        rust_i18n::t!("overview.outbound.all_proxies").into_owned(),
                    )
                    .size(ControlSize::Small)
                    .on_activate(move |window, cx| {
                        more_shell.navigate(RouteId::Proxies, window, cx);
                    }),
                );
            }

            chips
        });

        SegmentedRow::new()
            .id("overview-outbound-row")
            .padding_x(px(18.0))
            .padding_y(px(8.0))
            .clickable(can_select)
            .expanded(is_expanded)
            .child(header)
            .when_some(quick_switch_panel, |r, panel| r.child(panel))
    }
}
