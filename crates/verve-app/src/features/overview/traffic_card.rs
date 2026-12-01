//! Overview live traffic card: right-aligned 1m/5m switcher, inline telemetry metrics,
//! and compact GPU Canvas chart designed to sit cleanly above the fold at 1080×720.

use gpui::{Context, FontWeight, Hsla, ParentElement, Styled, div, px};
use gpui_material::{ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ControlSize};
use verve_core::TelemetrySlice;
use verve_ui_kit::{
    ChartWindow, SectionCard, TrafficChart, TrafficDataPoint, format_bytes, format_throughput_bps,
    segmented_group, theme_tokens,
};

use super::OverviewView;

impl OverviewView {
    pub(super) fn render_traffic_card(
        &self,
        telemetry: &TelemetrySlice,
        cx: &mut Context<Self>,
    ) -> SectionCard {
        let tokens = theme_tokens(cx);
        let view = cx.weak_entity();
        let selected_window = match self.chart_window {
            ChartWindow::OneMinute => "1m",
            ChartWindow::FiveMinutes => "5m",
        };
        let window_switcher = segmented_group(
            ButtonGroup::connected(
                "overview-chart-window",
                rust_i18n::t!("overview.traffic_card.window_label").into_owned(),
                [
                    ButtonGroupItem::new(
                        "1m",
                        rust_i18n::t!("overview.traffic_card.window_1m").into_owned(),
                    ),
                    ButtonGroupItem::new(
                        "5m",
                        rust_i18n::t!("overview.traffic_card.window_5m").into_owned(),
                    ),
                ],
            )
            .size(ControlSize::ExtraSmall)
            .selection(
                ButtonGroupSelection::SingleRequired,
                [selected_window.into()],
            )
            .on_change(move |selected, _, cx| {
                if let Some(first) = selected.first() {
                    let next = match first.as_ref() {
                        "5m" => ChartWindow::FiveMinutes,
                        _ => ChartWindow::OneMinute,
                    };
                    let _ = view.update(cx, |this, cx| {
                        this.chart_window = next;
                        cx.notify();
                    });
                }
            }),
        );

        let metric_chip = |label: String, value: String, accent: Hsla| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(8.0))
                .bg(tokens.surface_container)
                .border_1()
                .border_color(tokens.outline_variant)
                .child(
                    div()
                        .text_xs()
                        .text_color(tokens.on_surface_variant)
                        .child(label),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(accent)
                        .child(value),
                )
        };

        SectionCard::new()
            .title(rust_i18n::t!("overview.traffic_card.title").into_owned())
            .header_trailing(window_switcher)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(metric_chip(
                        rust_i18n::t!("overview.traffic_card.download").into_owned(),
                        format_throughput_bps(telemetry.download_bps),
                        tokens.primary,
                    ))
                    .child(metric_chip(
                        rust_i18n::t!("overview.traffic_card.upload").into_owned(),
                        format_throughput_bps(telemetry.upload_bps),
                        tokens.tertiary,
                    ))
                    .child(metric_chip(
                        rust_i18n::t!("overview.traffic_card.total_down").into_owned(),
                        format_bytes(telemetry.total_download_bytes),
                        tokens.on_surface,
                    ))
                    .child(metric_chip(
                        rust_i18n::t!("overview.traffic_card.total_up").into_owned(),
                        format_bytes(telemetry.total_upload_bytes),
                        tokens.on_surface,
                    ))
                    .child(metric_chip(
                        rust_i18n::t!("overview.traffic_card.memory").into_owned(),
                        format_bytes(telemetry.memory_bytes),
                        tokens.on_surface,
                    )),
            )
            .child(
                TrafficChart::from_iter_window(
                    telemetry.traffic_history.iter().map(|s| TrafficDataPoint {
                        up_bps: s.up_bps,
                        down_bps: s.down_bps,
                    }),
                    self.chart_window,
                )
                .height(px(74.0)),
            )
    }
}
