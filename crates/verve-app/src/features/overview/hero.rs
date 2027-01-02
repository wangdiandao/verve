//! Overview Hero Moment: `SoftBurstEmblem` bound to live `KernelHealthState`,
//! crisp typographic runtime metadata line, semantic service status pill,
//! on-demand interactive Exit IP chip with `MorphLoader`, tabular rolling-digit
//! throughput, totals and time controls on a single traffic surface.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Styled, Window, canvas, div, px,
};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt as _;
use gpui_material::theme::{ColorRole, CornerShape, TypeRole};
use gpui_material::{
    Chip, ChipColors, ChipStateColors, ControlBorder, ControlShapes, ControlSize, IconButton,
    SemanticTone, Text, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::ServiceStatus;
use verve_ui_kit::{
    ChartWindow, KernelHealthState, MorphLoader, NormalizedTrafficSeries, RollingThroughput,
    SoftBurstEmblem, ThemeTokens, TonalPill, TonalPillTone, TrafficChart, format_bytes,
    write_bytes,
};

use crate::shell::nav::symbol_icon;
use crate::shell::window::resolve_health_indicator_for_mode;

use super::{
    OverviewSnapshot, OverviewView, exit_ip_family_label, format_exit_ip_compact,
    format_exit_ip_details, format_exit_ip_route_label, format_exit_ip_summary,
    format_kernel_uptime, style_editorial_chip,
};

const EXIT_IP_DEFAULT_LEADING_WIDTH_PX: f32 = 456.0;
const EXIT_IP_ROW_GAP_PX: f32 = 12.0;
const EXIT_IP_CHIP_FIXED_OVERHEAD_PX: f32 = 204.0;
const EXIT_IP_PRIMARY_MIN_WIDTH_PX: f32 = 64.0;
const EXIT_IP_PRIMARY_MAX_WIDTH_PX: f32 = 280.0;
const STATUS_LEADING_WIDTH_BUCKET_PX: f32 = 8.0;
/// Minimum reserved horizontal width for the primary Download readout so the adjacent Upload
/// readout stays horizontally anchored across `0 B/s` .. `99.9 MB/s` fluctuations.
const DOWNLOAD_THROUGHPUT_ANCHOR_MIN_WIDTH_PX: f32 = 172.0;

/// Computes the maximum pixel width for the Exit IP chip's primary (`IP · location`) label so the
/// chip fits alongside the leading status group on one horizontal row across desktop and narrow
/// windows without squeezing or wrapping the service status pill.
fn exit_ip_primary_max_width(
    content_width: gpui::Pixels,
    measured_leading_width: Option<f32>,
) -> gpui::Pixels {
    let canvas_inner = f32::from(content_width);
    let leading = measured_leading_width.unwrap_or(EXIT_IP_DEFAULT_LEADING_WIDTH_PX);
    let available = canvas_inner - leading - EXIT_IP_ROW_GAP_PX - EXIT_IP_CHIP_FIXED_OVERHEAD_PX;
    px(available.clamp(EXIT_IP_PRIMARY_MIN_WIDTH_PX, EXIT_IP_PRIMARY_MAX_WIDTH_PX))
}

fn format_prefixed_bytes(prefix: &str, bytes: u64) -> String {
    let mut out = String::with_capacity(prefix.len() + 12);
    out.push_str(prefix);
    write_bytes(&mut out, bytes);
    out
}

impl OverviewView {
    pub(super) fn render_hero_moment(
        &self,
        snapshot: &OverviewSnapshot<'_>,
        chart_series: Arc<NormalizedTrafficSeries>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let runtime = snapshot.runtime;
        let telemetry = snapshot.telemetry;
        let settings = snapshot.settings;
        let tokens = snapshot.tokens;
        let now_unix_secs = snapshot.now_unix_secs;

        let mut metadata_line = String::new();
        if let Some(version) = runtime
            .kernel_version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            metadata_line.push_str(version);
            metadata_line.push_str(" · ");
        }
        metadata_line.push_str(&format!(":{}", runtime.mixed_port));
        if runtime.kernel_running {
            if runtime.kernel_started_at_unix_secs.is_some() {
                metadata_line.push_str(" · ");
                metadata_line.push_str(&format_kernel_uptime(
                    true,
                    runtime.kernel_started_at_unix_secs,
                    now_unix_secs,
                ));
            }
            if telemetry.memory_bytes > 0 {
                metadata_line.push_str(" · ");
                metadata_line.push_str(&rust_i18n::t!(
                    "shell.telemetry.ram",
                    value = format_bytes(telemetry.memory_bytes)
                ));
            }
        }

        let (resolved_health, _) =
            resolve_health_indicator_for_mode(runtime, settings.local.service_mode_enabled);
        let health_state = if self.is_kernel_lifecycle_busy() || runtime.kernel_transition.is_busy()
        {
            KernelHealthState::Starting
        } else {
            resolved_health
        };
        let hero_emblem = {
            let wrap = div().id("overview-hero-emblem").flex_none().child(
                SoftBurstEmblem::new("overview-hero-emblem-shape")
                    .size(px(32.0))
                    .health(health_state),
            );
            #[cfg(any(test, feature = "test-support"))]
            let wrap = wrap.test_support();
            wrap
        };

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

        let measured_leading_width = window
            .use_keyed_state("overview-status-leading-width", cx, |_, _| {
                Rc::new(Cell::new(None::<f32>))
            })
            .read(cx)
            .clone();
        let leading_measure_ref = Rc::clone(&measured_leading_width);
        let leading_has_exit_ip = self.exit_ip_state.is_some();
        let leading_measure = canvas(
            move |bounds, window, _| {
                let raw_width = f32::from(bounds.size.width);
                if raw_width > 0.0 {
                    // Quantize upwards into 8px buckets so 1Hz uptime/RAM kerning jitter never
                    // triggers spurious re-layouts while still reacting immediately to locale or
                    // service-pill changes.
                    let bucketed = (raw_width / STATUS_LEADING_WIDTH_BUCKET_PX).ceil()
                        * STATUS_LEADING_WIDTH_BUCKET_PX;
                    let changed = leading_measure_ref
                        .get()
                        .is_none_or(|prev| (prev - bucketed).abs() >= 1.0);
                    leading_measure_ref.set(Some(bucketed));
                    if changed && leading_has_exit_ip {
                        window.refresh();
                    }
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();

        let status_leading = {
            let group = div()
                .id("overview-status-leading")
                .relative()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(leading_measure)
                .child(hero_emblem)
                .child(Text::label_medium(metadata_line).color(ColorRole::OnSurfaceVariant))
                .child(
                    TonalPill::new(service_label)
                        .tone(service_tone)
                        .leading_dot(true),
                );
            #[cfg(any(test, feature = "test-support"))]
            let group = group.test_support();
            group
        };

        let exit_ip_primary_max_w = exit_ip_primary_max_width(
            verve_ui_kit::PageLayout::current(window, cx).content_width(),
            measured_leading_width.get(),
        );
        let exit_ip_chip = self.render_exit_ip_chip(tokens, exit_ip_primary_max_w, cx);

        let top_status_strip = {
            let strip = div()
                .id("overview-status-bar")
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(status_leading)
                .child(exit_ip_chip);
            #[cfg(any(test, feature = "test-support"))]
            let strip = strip.test_support();
            strip
        };

        let hero_throughput_row = div()
            .w_full()
            .px(px(18.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_end()
            .gap(px(24.0))
            .child(
                RollingThroughput::new("overview-hero-down-bps", telemetry.download_bps)
                    .value_role(TypeRole::DisplayLarge)
                    .unit_role(TypeRole::TitleMedium)
                    .emphasized(true)
                    .value_color(ColorRole::OnSurface)
                    .unit_color(ColorRole::Primary)
                    .arrow_suffix(" ↓")
                    .value_unit_gap(px(8.0))
                    .min_width(px(DOWNLOAD_THROUGHPUT_ANCHOR_MIN_WIDTH_PX)),
            )
            .child(
                RollingThroughput::new("overview-hero-up-bps", telemetry.upload_bps)
                    .value_role(TypeRole::HeadlineLarge)
                    .unit_role(TypeRole::TitleSmall)
                    .emphasized(true)
                    .value_color(ColorRole::OnSurfaceVariant)
                    .unit_color(ColorRole::Secondary)
                    .arrow_suffix(" ↑")
                    .value_unit_gap(px(6.0)),
            );

        let horizon_chart = TrafficChart::from_normalized(chart_series)
            .id("overview-traffic-chart")
            .borderless(true)
            .height(px(if window.viewport_size().height < px(640.0) {
                76.0
            } else {
                108.0
            }));

        let view_1m = cx.weak_entity();
        let view_5m = cx.weak_entity();
        let chip_1m = style_editorial_chip(
            Chip::filter(
                "overview-chart-window-1m",
                rust_i18n::t!("overview.traffic_card.window_1m").into_owned(),
            ),
            tokens,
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
            tokens,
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
            .pl(px(18.0))
            .pr(px(12.0))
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
                    .gap(px(24.0))
                    .child(
                        div()
                            .min_w(px(DOWNLOAD_THROUGHPUT_ANCHOR_MIN_WIDTH_PX))
                            .child(
                                Text::label_large(format_prefixed_bytes(
                                    "↓ ",
                                    telemetry.total_download_bytes,
                                ))
                                .color(ColorRole::Primary),
                            ),
                    )
                    .child(
                        Text::label_large(format_prefixed_bytes(
                            "↑ ",
                            telemetry.total_upload_bytes,
                        ))
                        .color(ColorRole::Secondary),
                    ),
            )
            .child(window_chips);

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(top_status_strip)
            .child(
                div()
                    .w_full()
                    .rounded(px(24.0))
                    .bg(tokens.surface_container_low)
                    .py(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(hero_throughput_row)
                    .child(horizon_chart)
                    .child(horizon_footer),
            )
    }

    fn render_exit_ip_chip(
        &self,
        tokens: &ThemeTokens,
        primary_max_width: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let exit_view_chip = cx.weak_entity();
        let exit_view_refresh = cx.weak_entity();
        let refresh_tip = rust_i18n::t!("overview.status_bar.exit_ip_refresh").into_owned();

        enum ExitIpTooltip {
            Plain(String),
            Rich { title: String, body: String },
        }

        let mut custom_content = None;
        let has_populated_result =
            !self.exit_ip_loading && self.exit_ip_error.is_none() && self.exit_ip_state.is_some();
        let is_stale =
            has_populated_result && self.exit_ip_state.as_ref().is_some_and(|state| state.stale);

        let (label, tone, tooltip) = if self.exit_ip_loading {
            (
                rust_i18n::t!("overview.status_bar.exit_ip_checking").into_owned(),
                SemanticTone::Default,
                ExitIpTooltip::Plain(refresh_tip.clone()),
            )
        } else if let Some(err) = self.exit_ip_error.as_deref() {
            (
                rust_i18n::t!("overview.status_bar.exit_ip_failed").into_owned(),
                SemanticTone::Danger,
                ExitIpTooltip::Plain(err.to_owned()),
            )
        } else if let Some(state) = &self.exit_ip_state {
            let info = &state.info;
            let route = format_exit_ip_route_label(info);
            let family = exit_ip_family_label(&info.ip);
            let compact = format_exit_ip_compact(info);
            let accessible_label = format!("{} · {route}", format_exit_ip_summary(info));
            let title = format!("{} ({family}) · {route}", info.ip.trim());
            let copy_hint = rust_i18n::t!("overview.status_bar.exit_ip_copy_hint").into_owned();
            let mut body_lines: Vec<String> = Vec::with_capacity(3);
            if let Some(details) = format_exit_ip_details(info) {
                body_lines.push(details);
            }
            if state.stale {
                body_lines
                    .push(rust_i18n::t!("overview.status_bar.exit_ip_stale_hint").into_owned());
            }
            body_lines.push(copy_hint);
            let body = body_lines.join("\n");
            custom_content = Some(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .min_w_0()
                    .child(Text::label_large(compact).truncate(primary_max_width))
                    .child(
                        div()
                            .flex_none()
                            .child(Text::label_large(format!(" · {route}"))),
                    ),
            );
            (
                accessible_label,
                SemanticTone::Default,
                ExitIpTooltip::Rich { title, body },
            )
        } else {
            (
                rust_i18n::t!("overview.status_bar.exit_ip").into_owned(),
                SemanticTone::Default,
                ExitIpTooltip::Plain(refresh_tip.clone()),
            )
        };

        let chip_id = if has_populated_result {
            "overview-exit-ip-copy"
        } else {
            "overview-exit-ip-refresh"
        };

        let mut chip = if tone == SemanticTone::Danger {
            Chip::assist(chip_id, label)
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
        } else if is_stale {
            Chip::assist(chip_id, label)
                .tonal(true)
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
                        container: Some(tokens.surface_container_high),
                        label: Some(tokens.on_surface_variant),
                        leading: Some(tokens.on_surface_variant),
                        trailing: Some(tokens.on_surface_variant),
                        border: Some(gpui::transparent_black()),
                    },
                    ..Default::default()
                })
        } else {
            style_editorial_chip(
                Chip::assist(chip_id, label),
                tokens,
                tokens.surface_container_high,
            )
        }
        .disabled(self.exit_ip_loading)
        .on_activate(move |window, cx| {
            let _ = exit_view_chip.update(cx, |this, cx| {
                if has_populated_result {
                    this.copy_exit_ip(cx);
                } else {
                    this.refresh_exit_ip(window, cx);
                }
            });
        });

        if let Some(content) = custom_content {
            chip = chip.content(content);
        }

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

        let tooltip_el = match tooltip {
            ExitIpTooltip::Plain(text) => Tooltip::plain("overview-exit-ip-tooltip", chip, text),
            ExitIpTooltip::Rich { title, body } => {
                Tooltip::rich("overview-exit-ip-tooltip", chip, title, body)
            }
        };

        let tooltip_slot = {
            let wrap = div()
                .id(if has_populated_result {
                    "overview-exit-ip-copy-slot"
                } else {
                    "overview-exit-ip-idle-slot"
                })
                .child(tooltip_el);
            #[cfg(any(test, feature = "test-support"))]
            let wrap = wrap.test_support();
            wrap
        };

        let mut section = div()
            .id("overview-exit-ip-section")
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .child(tooltip_slot);

        if has_populated_result {
            let refresh_btn = IconButton::standard(
                "overview-exit-ip-refresh",
                refresh_tip.clone(),
                symbol_icon(Symbol::REFRESH),
            )
            .size(ControlSize::ExtraSmall)
            .disabled(self.exit_ip_loading)
            .on_activate(move |window, cx| {
                let _ = exit_view_refresh.update(cx, |this, cx| {
                    this.refresh_exit_ip(window, cx);
                });
            });
            section = section.child(Tooltip::plain(
                "overview-exit-ip-refresh-tooltip",
                refresh_btn,
                refresh_tip,
            ));
        }

        #[cfg(any(test, feature = "test-support"))]
        let section = section.test_support();
        section
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_ip_primary_max_width_scales_within_bounds() {
        assert_eq!(exit_ip_primary_max_width(px(784.0), Some(384.0)), px(184.0));
        assert_eq!(exit_ip_primary_max_width(px(864.0), Some(384.0)), px(264.0));
        assert_eq!(exit_ip_primary_max_width(px(784.0), Some(320.0)), px(248.0));
        assert_eq!(exit_ip_primary_max_width(px(784.0), Some(456.0)), px(112.0));
        assert_eq!(exit_ip_primary_max_width(px(728.0), Some(456.0)), px(64.0));
        assert_eq!(exit_ip_primary_max_width(px(500.0), Some(456.0)), px(64.0));
        assert_eq!(exit_ip_primary_max_width(px(784.0), None), px(112.0));
    }
}
