//! Overview M3 Expressive Segmented Containment List (`24px` outer / `4px` inner corners):
//! - Row 1: Active Profile with source badge, quick switcher `Menu`, usage/expiry metrics,
//!   `WavyQuotaBar`, and single-click refresh button (native `IconButton::loading`).
//! - Row 2: Active Exit Node respecting `Rule` / `Global` / `Direct`, with crossfading
//!   `LatencyBadge`, single-click latency probe (native `IconButton::loading`), and native
//!   `editorial_collapsible` inline node quick-switch panel with smooth expand & collapse motion.

use std::time::Duration;

use gpui::{
    Context, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use gpui_material::theme::{ColorRole, CornerShape, LogicalEdges};
use gpui_material::{
    Button, Chip, ControlSize, IconButton, Menu, MenuItem, SemanticTone, Text, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{DEFAULT_DELAY_TEST_URL, ProfileSource};
use verve_core::kernel::{ProxyGroupKind, ProxyMode};
use verve_ui_kit::{
    CollapsibleColors, LatencyBadge, SegmentedGroup, SegmentedRow, TonalPill, TonalPillTone,
    WavyQuotaBar, editorial_collapsible, editorial_menu_style, format_bytes,
};

use crate::features::profile_metrics::{
    ProfileExpiryStatus, compute_quota_summary, resolve_profile_expiry,
};
use crate::shell::nav::{RouteId, symbol_icon, symbol_icon_filled};

use super::{
    DEFAULT_DELAY_TIMEOUT, OverviewSnapshot, OverviewView, select_primary_proxy_group,
    style_editorial_chip,
};

/// Maximum number of inline quick-switch node chips shown inside the expanded Overview outbound row.
pub const MAX_INLINE_QUICK_NODES: usize = 24;
const MAX_PROFILE_TRIGGER_CHARS: usize = 32;

/// Selects up to `limit` members for the Overview inline node quick-switch panel.
///
/// Preserves the original group order when `members.len() <= limit` or when `current_now` is
/// already within the first `limit` items. When `members.len() > limit` and `current_now` sits at
/// index `>= limit`, pins the active node first without duplication and fills the remaining
/// `limit - 1` slots from the start of the group.
#[must_use]
pub fn select_inline_quick_nodes<'a>(
    members: &'a [String],
    current_now: Option<&str>,
    limit: usize,
) -> Vec<&'a str> {
    if limit == 0 || members.is_empty() {
        return Vec::new();
    }
    if members.len() <= limit {
        return members.iter().map(String::as_str).collect();
    }
    if let Some(active_name) = current_now
        && let Some(pos) = members.iter().position(|name| name == active_name)
        && pos >= limit
    {
        let mut out = Vec::with_capacity(limit);
        out.push(members[pos].as_str());
        out.extend(
            members
                .iter()
                .map(String::as_str)
                .filter(|name| *name != active_name)
                .take(limit - 1),
        );
        return out;
    }
    members.iter().take(limit).map(String::as_str).collect()
}

fn truncate_display_label(label: &str, max_chars: usize) -> String {
    let mut chars = label.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        label.to_owned()
    }
}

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
        let tokens = snapshot.tokens;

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
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(8.))
                                .child(
                                    Button::tonal(
                                        "overview-import-local",
                                        rust_i18n::t!("profiles.new_local_btn").into_owned(),
                                    )
                                    .size(ControlSize::Small)
                                    .leading_icon(symbol_icon(Symbol::UPLOAD_FILE))
                                    .on_activate(
                                        |window, cx| {
                                            window.dispatch_action(
                                                Box::new(crate::shell::OpenLocalProfile),
                                                cx,
                                            );
                                        },
                                    ),
                                )
                                .child(
                                    Button::filled(
                                        "overview-import-subscription",
                                        rust_i18n::t!("overview.profile_card.import_subscription")
                                            .into_owned(),
                                    )
                                    .size(ControlSize::Small)
                                    .leading_icon(symbol_icon(Symbol::ADD))
                                    .on_activate(
                                        move |window, cx| {
                                            empty_shell.navigate(RouteId::Profiles, window, cx);
                                        },
                                    ),
                                ),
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
                .radio(is_active)
                .on_activate(move |_, _| {
                    activate_commands.activate_profile(target_id.clone());
                })
            })
            .collect();

        let trigger_label =
            truncate_display_label(&current_profile_label, MAX_PROFILE_TRIGGER_CHARS);
        let profile_switcher = div().max_w(px(280.0)).min_w_0().overflow_hidden().child(
            Menu::new(
                "overview-profile-switcher",
                (if active_entry.is_some() {
                    Button::text("overview-profile-switcher-trigger", trigger_label)
                        .size(ControlSize::ExtraSmall)
                } else {
                    Button::filled("overview-profile-switcher-trigger", trigger_label)
                        .size(ControlSize::Small)
                })
                .trailing_icon(symbol_icon(Symbol::ARROW_DROP_DOWN)),
                profile_menu_items,
            )
            .accessible_label(current_profile_label)
            .appearance(editorial_menu_style()),
        );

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
                let btn = IconButton::tonal(
                    "overview-profile-refresh",
                    label.clone(),
                    symbol_icon(Symbol::REFRESH),
                )
                .size(ControlSize::ExtraSmall)
                .loading(is_refreshing)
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
                    .animate_wave(true)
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
        let tokens = snapshot.tokens;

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
            let proxies_shell = self.shell.clone();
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
                );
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
        let probe_delay_url = delay_url.clone();
        let probe_tooltip = rust_i18n::t!(
            "overview.outbound.probe_tooltip",
            node = current_display.as_str()
        )
        .into_owned();
        let probe_btn = Tooltip::plain(
            "overview-outbound-probe-tooltip",
            IconButton::tonal(
                "overview-outbound-probe",
                probe_tooltip.clone(),
                symbol_icon(Symbol::SPEED),
            )
            .size(ControlSize::ExtraSmall)
            .disabled(probe_target.is_none() || !runtime.kernel_running)
            .loading(current_testing)
            .on_activate(move |_, _| {
                if let Some(node) = probe_target.as_ref() {
                    probe_commands.test_delay(node.clone(), probe_delay_url.clone(), delay_timeout);
                }
            }),
            probe_tooltip,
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

        let can_select =
            runtime.kernel_running && group.kind == ProxyGroupKind::Select && !group.all.is_empty();
        let is_expanded = self.outbound_expanded && can_select;
        let expand_label = rust_i18n::t!("overview.outbound.selector_label").into_owned();

        let header_content = div()
            .id("overview-outbound-toggle-area")
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(10.0))
            .child(
                Text::title_medium(current_display)
                    .emphasized(true)
                    .color(ColorRole::OnSurface),
            )
            .child(TonalPill::new(group.name.clone()).tone(TonalPillTone::Secondary))
            .when_some(current_proto, |row, proto| {
                row.child(TonalPill::new(proto).tone(TonalPillTone::Neutral))
            });

        let trailing_actions = div()
            .id("overview-outbound-actions")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(|_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                LatencyBadge::new(current_delay)
                    .id("overview-outbound-latency")
                    .testing(current_testing),
            )
            .child(probe_btn)
            .child(all_proxies_btn);

        let toggle_view = cx.weak_entity();
        let mut collapsible =
            editorial_collapsible("overview-outbound-collapsible", expand_label, is_expanded)
                .disabled(!can_select)
                .shape(CornerShape::Radii(if is_expanded {
                    [22.0; 4]
                } else {
                    [4.0, 4.0, 24.0, 24.0]
                }))
                .colors(CollapsibleColors {
                    container: Some(gpui::transparent_black()),
                    disabled_title: Some(tokens.on_surface),
                    disabled_icon: Some(tokens.on_surface_variant.opacity(0.38)),
                    ..Default::default()
                })
                .leading(
                    div()
                        .flex_none()
                        .text_color(tokens.primary)
                        .child(symbol_icon_filled(Symbol::PUBLIC).size(px(20.0))),
                )
                .header_content(header_content)
                .trailing(trailing_actions)
                .content_padding(LogicalEdges {
                    top: 4.0,
                    bottom: 14.0,
                    start: 18.0,
                    end: 18.0,
                })
                .on_open_change(move |open, _, cx| {
                    let _ = toggle_view.update(cx, |this, cx| {
                        if this.outbound_expanded != open {
                            this.outbound_expanded = open;
                            cx.notify();
                        }
                    });
                });

        if can_select {
            let visible_nodes = select_inline_quick_nodes(
                &group.all,
                current_now.as_deref(),
                MAX_INLINE_QUICK_NODES,
            );
            let mut chips = div()
                .id("overview-outbound-quick-switch")
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0));

            for (idx, member) in visible_nodes.into_iter().enumerate() {
                let is_selected = current_now.as_deref() == Some(member);
                let delay = proxies.nodes.get(member).and_then(|n| n.latest_delay_ms);
                let chip_label = match delay {
                    Some(ms) => format!("{member} · {ms} ms"),
                    None => member.to_owned(),
                };
                let select_commands = self.commands.clone();
                let target_group = group_name.clone();
                let target_node = member.to_owned();

                chips = chips.child(
                    style_editorial_chip(
                        Chip::filter(format!("overview-outbound-opt-{idx}"), chip_label),
                        tokens,
                        tokens.surface_container_high,
                    )
                    .selected(is_selected)
                    .on_change(move |_, _, _| {
                        if !is_selected {
                            select_commands.select_proxy(target_group.clone(), target_node.clone());
                        }
                    }),
                );
            }

            let group_testing = group
                .all
                .iter()
                .any(|node| proxies.delay_testing.contains(node));
            let group_test_commands = self.commands.clone();
            let group_test_name = group_name.clone();
            let group_test_url = delay_url;
            let group_test_tooltip =
                rust_i18n::t!("proxies.test_group_tooltip", group = group.name.as_str())
                    .into_owned();
            let test_group_btn = Tooltip::plain(
                "overview-outbound-test-group-tooltip",
                Button::tonal(
                    "overview-outbound-test-group",
                    rust_i18n::t!("overview.outbound.test_group").into_owned(),
                )
                .size(ControlSize::Small)
                .leading_icon(symbol_icon(Symbol::SPEED))
                .loading(group_testing)
                .disabled(!runtime.kernel_running || group_testing)
                .on_activate(move |_, _| {
                    group_test_commands.test_group_delay(
                        group_test_name.clone(),
                        group_test_url.clone(),
                        delay_timeout,
                    );
                }),
                group_test_tooltip,
            );

            let more_btn = (group.all.len() > MAX_INLINE_QUICK_NODES).then(|| {
                let more_shell = self.shell.clone();
                Button::text(
                    "overview-outbound-more",
                    rust_i18n::t!("overview.outbound.all_proxies").into_owned(),
                )
                .size(ControlSize::Small)
                .on_activate(move |window, cx| {
                    more_shell.navigate(RouteId::Proxies, window, cx);
                })
            });

            let footer_actions = div()
                .id("overview-outbound-quick-actions")
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(test_group_btn)
                .when_some(more_btn, |row, btn| row.child(btn));

            let panel = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(chips)
                .child(footer_actions);

            collapsible = collapsible.content(panel);
        }

        SegmentedRow::new()
            .id("overview-outbound-row")
            .padding_x(px(0.0))
            .padding_y(px(0.0))
            .expanded(is_expanded)
            .child(collapsible)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_inline_quick_nodes_pins_active_node_past_limit_without_duplication() {
        let members: Vec<String> = (0..30).map(|i| format!("node-{i:02}")).collect();

        // Active node past index 24 is pinned at index 0, followed by first 23 items.
        let pinned = select_inline_quick_nodes(&members, Some("node-27"), MAX_INLINE_QUICK_NODES);
        assert_eq!(pinned.len(), MAX_INLINE_QUICK_NODES);
        assert_eq!(pinned[0], "node-27");
        assert_eq!(pinned[1], "node-00");
        assert_eq!(pinned[23], "node-22");
        assert_eq!(
            pinned.iter().filter(|&&name| name == "node-27").count(),
            1,
            "pinned active node must appear exactly once"
        );

        // Active node already within first 24 keeps original order.
        let in_window =
            select_inline_quick_nodes(&members, Some("node-05"), MAX_INLINE_QUICK_NODES);
        assert_eq!(in_window.len(), MAX_INLINE_QUICK_NODES);
        assert_eq!(in_window[0], "node-00");
        assert_eq!(in_window[5], "node-05");
        assert_eq!(in_window[23], "node-23");

        // Small group returns all members in order.
        let small: Vec<String> = (0..5).map(|i| format!("n-{i}")).collect();
        assert_eq!(
            select_inline_quick_nodes(&small, Some("n-4"), MAX_INLINE_QUICK_NODES),
            vec!["n-0", "n-1", "n-2", "n-3", "n-4"]
        );

        // Edge case: limit == 1 pins active node cleanly.
        assert_eq!(
            select_inline_quick_nodes(&small, Some("n-4"), 1),
            vec!["n-4"]
        );
    }
}
