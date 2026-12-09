//! Overview Hero Moment: `SoftBurstEmblem` bound to live `KernelHealthState`,
//! crisp typographic runtime metadata line, semantic service status pill,
//! on-demand interactive Exit IP chip with `MorphLoader`, smoothly interpolated
//! Display/Headline live throughput directly on `surface`, and generous `108px`
//! borderless Wavy Activity Horizon.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    Context, ElementId, InteractiveElement, IntoElement, ParentElement, Styled, Window, canvas,
    div, px,
};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt as _;
use gpui_material::foundation::{animate_with_status, current_material_theme};
use gpui_material::theme::{ColorRole, CornerShape, MotionKind, MotionSpec, MotionSpeed};
use gpui_material::{
    Chip, ChipColors, ChipStateColors, ControlBorder, ControlShapes, SemanticTone, Text, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::ServiceStatus;
use verve_ui_kit::{
    ChartWindow, KernelHealthState, MorphLoader, NormalizedTrafficSeries, SoftBurstEmblem,
    ThemeTokens, TonalPill, TonalPillTone, TrafficChart, format_bytes, write_bytes,
};

use crate::shell::nav::symbol_icon;
use crate::shell::resolve_health_indicator;

use super::{
    OverviewSnapshot, OverviewView, format_exit_ip_compact, format_exit_ip_details,
    format_exit_ip_summary, format_kernel_uptime, split_throughput_value_unit,
    style_editorial_chip,
};

const THROUGHPUT_UNITS: [&str; 6] = ["B/s", "KB/s", "MB/s", "GB/s", "TB/s", "PB/s"];
const OVERVIEW_CANVAS_MAX_WIDTH_PX: f32 = 840.0;
const OVERVIEW_CANVAS_HORIZONTAL_PADDING_PX: f32 = 56.0;
const EXIT_IP_DEFAULT_LEADING_WIDTH_PX: f32 = 456.0;
const EXIT_IP_ROW_GAP_PX: f32 = 12.0;
const EXIT_IP_CHIP_FIXED_OVERHEAD_PX: f32 = 132.0;
const EXIT_IP_PRIMARY_MIN_WIDTH_PX: f32 = 64.0;
const EXIT_IP_PRIMARY_MAX_WIDTH_PX: f32 = 280.0;
const STATUS_LEADING_WIDTH_BUCKET_PX: f32 = 8.0;

/// Computes the maximum pixel width for the Exit IP chip's primary (`IP · location`) label so the
/// chip fits alongside the leading status group on one horizontal row across desktop and narrow
/// windows without squeezing or wrapping the service status pill.
fn exit_ip_primary_max_width(
    viewport_width: gpui::Pixels,
    measured_leading_width: Option<f32>,
) -> gpui::Pixels {
    let canvas_inner = f32::from(viewport_width).min(OVERVIEW_CANVAS_MAX_WIDTH_PX)
        - OVERVIEW_CANVAS_HORIZONTAL_PADDING_PX;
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

/// Decomposes a throughput rate in bytes/sec into `(unit_index, scaled_value)` matching
/// `verve_ui_kit::write_bytes` binary (`1024`) scaling so animated scalars stay within
/// `[0.0, 1024.0)` and settle cleanly under `f32` spring precision.
fn decompose_throughput(bps: u64) -> (usize, f32) {
    if bps < 1024 {
        return (0, bps as f32);
    }
    let bit_len = u64::BITS - bps.leading_zeros();
    let unit_index = (((bit_len - 1) / 10) as usize).min(THROUGHPUT_UNITS.len() - 1);
    let divisor = (1_u64 << (10 * unit_index)) as f64;
    (unit_index, ((bps as f64) / divisor) as f32)
}

/// Formats an in-flight animated throughput value for `unit_index` using the same decimal
/// precision rules as `verve_ui_kit::write_bytes`.
fn format_animated_throughput(unit_index: usize, value: f32) -> (String, String) {
    let clamped = value.max(0.0);
    let unit = THROUGHPUT_UNITS[unit_index.min(THROUGHPUT_UNITS.len() - 1)].to_owned();
    let formatted = if unit_index == 0 {
        format!("{}", clamped.round().clamp(0.0, 1023.0) as u64)
    } else if unit_index <= 2 {
        format!("{clamped:.1}")
    } else {
        format!("{clamped:.2}")
    };
    (formatted, unit)
}

/// Smoothly interpolates displayed throughput numbers over a short Material `Effects/Fast` window
/// when updates remain within the same binary unit, settling at `0fps` idle once within epsilon.
///
/// Snaps immediately on unit boundary changes, when `cx.reduce_motion()` is enabled, or when
/// `!window.is_visible() || !window.is_window_active()`.
fn animated_throughput_value_unit(
    id: impl Into<ElementId>,
    target_bps: u64,
    window: &mut Window,
    cx: &mut gpui::App,
) -> (String, String) {
    let id = id.into();
    let (unit_index, target_val) = decompose_throughput(target_bps);
    let last_unit = window.use_keyed_state((id.clone(), "unit"), cx, |_, _| unit_index);
    let unit_changed = if *last_unit.read(cx) == unit_index {
        false
    } else {
        last_unit.update(cx, |stored, _| *stored = unit_index);
        true
    };

    let snap =
        unit_changed || cx.reduce_motion() || !window.is_visible() || !window.is_window_active();
    let spec = if snap {
        MotionSpec::Instant
    } else {
        current_material_theme(window, cx).motion.spec(
            MotionKind::Effects,
            MotionSpeed::Fast,
            false,
        )
    };

    let sample = animate_with_status((id, "value"), target_val, spec, window, cx);
    if snap || sample.status.is_settled() {
        split_throughput_value_unit(target_bps)
    } else {
        format_animated_throughput(unit_index, sample.value)
    }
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
        let ram_value = if runtime.kernel_running && telemetry.memory_bytes > 0 {
            format_bytes(telemetry.memory_bytes)
        } else {
            "--".to_owned()
        };
        let ram_label = rust_i18n::t!("shell.telemetry.ram", value = ram_value).into_owned();
        let metadata_line = format!("{kernel_version} · {mixed_port} · {uptime} · {ram_label}");

        let (resolved_health, _) = resolve_health_indicator(runtime);
        let health_state = if self.is_kernel_lifecycle_busy() {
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
        let leading_has_exit_ip = self.exit_ip.is_some();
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

        let exit_ip_primary_max_w =
            exit_ip_primary_max_width(window.viewport_size().width, measured_leading_width.get());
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

        let (down_val, down_unit) = animated_throughput_value_unit(
            "overview-hero-down-bps",
            telemetry.download_bps,
            window,
            cx,
        );
        let (up_val, up_unit) = animated_throughput_value_unit(
            "overview-hero-up-bps",
            telemetry.upload_bps,
            window,
            cx,
        );

        let hero_throughput_row = div()
            .w_full()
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
            );

        let horizon_chart = TrafficChart::from_normalized(chart_series)
            .id("overview-traffic-chart")
            .borderless(true)
            .height(px(108.0));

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
                        Text::label_large(format_prefixed_bytes(
                            "↓ ",
                            telemetry.total_download_bytes,
                        ))
                        .color(ColorRole::OnSurfaceVariant),
                    )
                    .child(
                        Text::label_large(format_prefixed_bytes(
                            "↑ ",
                            telemetry.total_upload_bytes,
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

    fn render_exit_ip_chip(
        &self,
        tokens: &ThemeTokens,
        primary_max_width: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let exit_view = cx.weak_entity();
        let refresh_tip = rust_i18n::t!("overview.status_bar.exit_ip_refresh").into_owned();

        enum ExitIpTooltip {
            Plain(String),
            Rich { title: String, body: String },
        }

        let mut custom_content = None;
        let (label, tone, tooltip) = if self.exit_ip_loading {
            (
                rust_i18n::t!("overview.status_bar.exit_ip_checking").into_owned(),
                SemanticTone::Default,
                ExitIpTooltip::Plain(refresh_tip),
            )
        } else if let Some(err) = self.exit_ip_error.as_deref() {
            (
                rust_i18n::t!("overview.status_bar.exit_ip_failed").into_owned(),
                SemanticTone::Danger,
                ExitIpTooltip::Plain(err.to_owned()),
            )
        } else if let Some(info) = &self.exit_ip {
            let route = if info.via_proxy {
                rust_i18n::t!("overview.status_bar.exit_ip_proxy").into_owned()
            } else {
                rust_i18n::t!("overview.status_bar.exit_ip_direct").into_owned()
            };
            let compact = format_exit_ip_compact(info);
            let accessible_label = format!("{} · {route}", format_exit_ip_summary(info));
            let title = format!("{} · {route}", info.ip.trim());
            let body = match format_exit_ip_details(info) {
                Some(details) => format!("{details}\n{refresh_tip}"),
                None => refresh_tip,
            };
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
                ExitIpTooltip::Plain(refresh_tip),
            )
        };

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
                tokens,
                tokens.surface_container_high,
            )
        }
        .disabled(self.exit_ip_loading)
        .on_activate(move |window, cx| {
            let _ = exit_view.update(cx, |this, cx| {
                this.refresh_exit_ip(window, cx);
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

        let section = div()
            .id("overview-exit-ip-section")
            .flex_none()
            .child(tooltip_el);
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
        assert_eq!(
            exit_ip_primary_max_width(px(1080.0), Some(384.0)),
            px(256.0)
        );
        assert_eq!(
            exit_ip_primary_max_width(px(1920.0), Some(384.0)),
            px(256.0)
        );
        assert_eq!(
            exit_ip_primary_max_width(px(1080.0), Some(320.0)),
            px(280.0)
        );
        assert_eq!(
            exit_ip_primary_max_width(px(1080.0), Some(456.0)),
            px(184.0)
        );
        assert_eq!(exit_ip_primary_max_width(px(760.0), Some(456.0)), px(104.0));
        assert_eq!(exit_ip_primary_max_width(px(500.0), Some(456.0)), px(64.0));
        assert_eq!(exit_ip_primary_max_width(px(1080.0), None), px(184.0));
    }

    #[test]
    fn decomposed_throughput_matches_standard_formatter_across_units() {
        for bps in [
            0_u64,
            512,
            1_024,
            32_768,
            1_572_864,
            128 * 1024 * 1024,
            3 * 1024 * 1024 * 1024,
        ] {
            let (unit_idx, value) = decompose_throughput(bps);
            assert_eq!(
                format_animated_throughput(unit_idx, value),
                split_throughput_value_unit(bps),
                "mismatch for {bps} bps"
            );
        }
    }
}
