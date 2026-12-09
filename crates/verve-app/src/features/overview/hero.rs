//! Overview Hero Moment: `SoftBurstEmblem` bound to live `KernelHealthState`,
//! crisp typographic runtime metadata line, semantic service status pill,
//! on-demand interactive Exit IP chip with `MorphLoader`, smoothly interpolated
//! Display/Headline live throughput directly on `surface`, and generous `108px`
//! borderless Wavy Activity Horizon.

use std::sync::Arc;

use gpui::{
    Context, ElementId, InteractiveElement, IntoElement, ParentElement, Styled, Window, div, px,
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
    OverviewSnapshot, OverviewView, format_exit_ip_summary, format_kernel_uptime,
    split_throughput_value_unit, style_editorial_chip,
};

const THROUGHPUT_UNITS: [&str; 6] = ["B/s", "KB/s", "MB/s", "GB/s", "TB/s", "PB/s"];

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

        let status_leading = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(10.0))
            .child(hero_emblem)
            .child(Text::label_medium(metadata_line).color(ColorRole::OnSurfaceVariant))
            .child(
                TonalPill::new(service_label)
                    .tone(service_tone)
                    .leading_dot(true),
            );

        let exit_ip_chip = self.render_exit_ip_chip(tokens, cx);

        let top_status_strip = div()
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
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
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

#[cfg(test)]
mod tests {
    use super::*;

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
