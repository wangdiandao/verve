//! Overview Hero Moment: breathing `SoftBurstEmblem`, crisp `TonalPill` runtime strip,
//! on-demand interactive Exit IP chip with `MorphLoader`, giant emphasized Display/Headline
//! live throughput directly on `surface`, and borderless Wavy Activity Horizon.

use gpui::{Context, InteractiveElement, IntoElement, ParentElement, Styled, div, px};
use gpui_material::theme::{ColorRole, CornerShape};
use gpui_material::{
    Chip, ChipColors, ChipStateColors, ControlBorder, ControlShapes, SemanticTone, Text, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::ServiceStatus;
use verve_core::kernel::ProxyMode;
use verve_ui_kit::{
    ChartWindow, KernelHealthState, LatencyBadge, MorphLoader, SoftBurstEmblem, TonalPill,
    TonalPillTone, TrafficChart, TrafficDataPoint, format_bytes, theme_tokens,
};

use crate::shell::nav::symbol_icon;
use crate::shell::window::resolve_health_indicator;

use super::{
    OverviewSnapshot, OverviewView, format_exit_ip_summary, format_kernel_uptime,
    select_primary_proxy_group, split_throughput_value_unit, style_editorial_chip,
};

impl OverviewView {
    pub(super) fn render_hero_moment(
        &self,
        snapshot: &OverviewSnapshot<'_>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let runtime = snapshot.runtime;
        let proxies = snapshot.proxies;
        let telemetry = snapshot.telemetry;
        let settings = snapshot.settings;
        let now_unix_secs = snapshot.now_unix_secs;

        let (health_state, _) = resolve_health_indicator(runtime);
        // Keep the hero SoftBurst serene: Sage primary when running, calm neutral when stopped
        // or when service needs repair (service-repair stays as a clean tonal pill, never a loud
        // red SoftBurst).
        let emblem_health = match health_state {
            KernelHealthState::Running => KernelHealthState::Running,
            KernelHealthState::Starting => KernelHealthState::Starting,
            KernelHealthState::Stopped | KernelHealthState::Fault => KernelHealthState::Stopped,
        };

        let kernel_version = runtime
            .kernel_version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("--")
            .to_owned();
        let mixed_port = format!(":{}", runtime.mixed_port);
        let uptime = format_kernel_uptime(
            runtime.kernel_running,
            runtime.kernel_started_at_unix_secs,
            now_unix_secs,
        );

        let (service_label, service_tone) = if runtime.service_needs_repair {
            (
                rust_i18n::t!("overview.status_bar.service_needs_repair").into_owned(),
                TonalPillTone::Error,
            )
        } else if settings.local.service_mode_enabled {
            match &runtime.service_status {
                ServiceStatus::Available { .. } => (
                    rust_i18n::t!("overview.status_bar.service_active").into_owned(),
                    TonalPillTone::Primary,
                ),
                ServiceStatus::Unavailable { .. } => (
                    rust_i18n::t!("overview.status_bar.service_unavailable").into_owned(),
                    TonalPillTone::Error,
                ),
                ServiceStatus::Unknown => (
                    rust_i18n::t!("overview.status_bar.service_probing").into_owned(),
                    TonalPillTone::Neutral,
                ),
            }
        } else {
            match &runtime.service_status {
                ServiceStatus::Available { .. } => (
                    rust_i18n::t!("overview.status_bar.service_direct_ready").into_owned(),
                    TonalPillTone::Secondary,
                ),
                ServiceStatus::Unavailable { .. } | ServiceStatus::Unknown => (
                    rust_i18n::t!("overview.status_bar.service_direct").into_owned(),
                    TonalPillTone::Neutral,
                ),
            }
        };

        let status_pills = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(
                TonalPill::new(kernel_version).tone(if runtime.kernel_running {
                    TonalPillTone::Primary
                } else {
                    TonalPillTone::Neutral
                }),
            )
            .child(TonalPill::new(mixed_port))
            .child(TonalPill::new(uptime))
            .child(
                TonalPill::new(service_label)
                    .tone(service_tone)
                    .leading_dot(true),
            );

        let exit_ip_chip = self.render_exit_ip_chip(cx);

        let top_status_strip = div()
            .id("overview-status-bar")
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
                    .flex_wrap()
                    .items_center()
                    .gap(px(14.0))
                    .child(
                        SoftBurstEmblem::new("overview-hero-emblem")
                            .size(px(36.0))
                            .health(emblem_health),
                    )
                    .child(status_pills),
            )
            .child(exit_ip_chip);

        let (down_val, down_unit) = split_throughput_value_unit(telemetry.download_bps);
        let (up_val, up_unit) = split_throughput_value_unit(telemetry.upload_bps);

        let primary_group = select_primary_proxy_group(&proxies.groups, runtime.proxy_mode);
        let active_node_latency = if runtime.proxy_mode != ProxyMode::Direct {
            primary_group.map(|group| {
                let delay = group
                    .now
                    .as_ref()
                    .and_then(|node| proxies.nodes.get(node))
                    .and_then(|meta| meta.latest_delay_ms);
                let testing = group
                    .now
                    .as_ref()
                    .is_some_and(|node| proxies.delay_testing.contains(node));
                LatencyBadge::new(delay).testing(testing)
            })
        } else {
            None
        };

        let ram_value = if runtime.kernel_running && telemetry.memory_bytes > 0 {
            format_bytes(telemetry.memory_bytes)
        } else {
            "--".to_owned()
        };
        let ram_pill =
            TonalPill::new(rust_i18n::t!("shell.telemetry.ram", value = ram_value).into_owned());

        let mut right_hero_pills = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .pb(px(6.0));
        if let Some(badge) = active_node_latency {
            right_hero_pills = right_hero_pills.child(badge);
        }
        right_hero_pills = right_hero_pills.child(ram_pill);

        let hero_throughput_row = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_end()
            .justify_between()
            .gap(px(16.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_baseline()
                    .gap(px(28.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_baseline()
                            .gap(px(8.0))
                            .child(
                                Text::display_large(down_val)
                                    .emphasized(true)
                                    .color(ColorRole::OnSurface),
                            )
                            .child(
                                Text::title_medium(format!("{down_unit} ↓"))
                                    .emphasized(true)
                                    .color(ColorRole::Primary),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_baseline()
                            .gap(px(6.0))
                            .child(
                                Text::headline_large(up_val)
                                    .emphasized(true)
                                    .color(ColorRole::OnSurfaceVariant),
                            )
                            .child(
                                Text::title_small(format!("{up_unit} ↑"))
                                    .emphasized(true)
                                    .color(ColorRole::Secondary),
                            ),
                    ),
            )
            .child(right_hero_pills);

        let horizon_chart = TrafficChart::from_iter_window(
            telemetry.traffic_history.iter().map(|s| TrafficDataPoint {
                up_bps: s.up_bps,
                down_bps: s.down_bps,
            }),
            self.chart_window,
        )
        .borderless(true)
        .height(px(74.0));

        let tokens = theme_tokens(cx);
        let view_1m = cx.weak_entity();
        let view_5m = cx.weak_entity();
        let chip_1m = style_editorial_chip(
            Chip::filter(
                "overview-chart-window-1m",
                rust_i18n::t!("overview.traffic_card.window_1m").into_owned(),
            ),
            &tokens,
            tokens.surface_container_high,
        )
        .selected(self.chart_window == ChartWindow::OneMinute)
        .on_change(move |selected, _, cx| {
            if selected {
                let _ = view_1m.update(cx, |this, cx| {
                    this.set_chart_window(ChartWindow::OneMinute, cx);
                });
            }
        });
        let chip_5m = style_editorial_chip(
            Chip::filter(
                "overview-chart-window-5m",
                rust_i18n::t!("overview.traffic_card.window_5m").into_owned(),
            ),
            &tokens,
            tokens.surface_container_high,
        )
        .selected(self.chart_window == ChartWindow::FiveMinutes)
        .on_change(move |selected, _, cx| {
            if selected {
                let _ = view_5m.update(cx, |this, cx| {
                    this.set_chart_window(ChartWindow::FiveMinutes, cx);
                });
            }
        });
        let window_chips = div()
            .id("overview-chart-window")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(chip_1m)
            .child(chip_5m);

        let horizon_footer = div()
            .w_full()
            .px(px(4.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(16.0))
                    .child(
                        Text::label_large(format!(
                            "↓ {}",
                            format_bytes(telemetry.total_download_bytes)
                        ))
                        .color(ColorRole::OnSurfaceVariant),
                    )
                    .child(
                        Text::label_large(format!(
                            "↑ {}",
                            format_bytes(telemetry.total_upload_bytes)
                        ))
                        .color(ColorRole::OnSurfaceVariant),
                    ),
            )
            .child(window_chips);

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(top_status_strip)
            .child(hero_throughput_row)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(horizon_chart)
                    .child(horizon_footer),
            )
    }

    fn render_exit_ip_chip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let exit_view = cx.weak_entity();
        let refresh_tip = rust_i18n::t!("overview.status_bar.exit_ip_refresh").into_owned();

        let (label, tone, tooltip_text) = if self.exit_ip_loading {
            (
                rust_i18n::t!("overview.status_bar.exit_ip_checking").into_owned(),
                SemanticTone::Default,
                refresh_tip,
            )
        } else if let Some(err) = self.exit_ip_error.as_deref() {
            (
                rust_i18n::t!("overview.status_bar.exit_ip_failed").into_owned(),
                SemanticTone::Danger,
                err.to_owned(),
            )
        } else if let Some(info) = &self.exit_ip {
            let route = if info.via_proxy {
                rust_i18n::t!("overview.status_bar.exit_ip_proxy").into_owned()
            } else {
                rust_i18n::t!("overview.status_bar.exit_ip_direct").into_owned()
            };
            (
                format!("{} · {route}", format_exit_ip_summary(info)),
                SemanticTone::Default,
                refresh_tip,
            )
        } else {
            (
                rust_i18n::t!("overview.status_bar.exit_ip").into_owned(),
                SemanticTone::Default,
                refresh_tip,
            )
        };

        let tokens = theme_tokens(cx);
        let mut chip = if tone == SemanticTone::Danger {
            Chip::assist("overview-exit-ip-refresh", label)
                .tonal(true)
                .tone(tone)
                .border(ControlBorder {
                    width: px(0.0),
                    color: gpui::transparent_black(),
                })
                .shapes(ControlShapes {
                    resting: Some(CornerShape::Full),
                    pressed: Some(CornerShape::uniform(14.0)),
                    checked: Some(CornerShape::uniform(14.0)),
                })
                .colors(ChipColors {
                    enabled: ChipStateColors {
                        container: Some(tokens.error_container),
                        label: Some(tokens.on_error_container),
                        leading: Some(tokens.on_error_container),
                        trailing: Some(tokens.on_error_container),
                        border: Some(gpui::transparent_black()),
                    },
                    ..Default::default()
                })
        } else {
            style_editorial_chip(
                Chip::assist("overview-exit-ip-refresh", label),
                &tokens,
                tokens.surface_container_high,
            )
        }
        .disabled(self.exit_ip_loading)
        .on_activate(move |window, cx| {
            let _ = exit_view.update(cx, |this, cx| {
                this.refresh_exit_ip(window, cx);
            });
        });

        if self.exit_ip_loading {
            chip = chip.leading_icon(
                MorphLoader::new(
                    "overview-exit-ip-loader",
                    rust_i18n::t!("overview.status_bar.exit_ip_checking").into_owned(),
                )
                .size(px(16.0)),
            );
        } else if self.exit_ip_error.is_some() {
            chip = chip.leading_icon(symbol_icon(Symbol::ERROR).size(px(16.0)));
        } else {
            chip = chip.leading_icon(symbol_icon(Symbol::MY_LOCATION).size(px(16.0)));
        }

        div()
            .id("overview-exit-ip-section")
            .flex_none()
            .child(Tooltip::plain(
                "overview-exit-ip-tooltip",
                chip,
                tooltip_text,
            ))
    }
}
