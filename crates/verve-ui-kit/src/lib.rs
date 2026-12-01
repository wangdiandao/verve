//! Material 3 design system thin wrapper for Verve (`0.0.2`).
//!
//! Provides Material 3 theme setup, semantic status/latency tokens, formatting helpers,
//! stateless UI primitives, and GPU Canvas traffic visualizations with zero domain state.

#![warn(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

pub mod chart;
pub mod format;
pub mod primitives;
pub mod theme;

pub use chart::{
    ChartWindow, MiniSparkline, NormalizedTrafficSeries, TrafficChart, TrafficDataPoint,
    normalize_series, normalize_series_from_iter,
};
pub use format::{
    format_bytes, format_bytes_shared, format_duration_hms, format_elapsed_compact,
    format_elapsed_compact_shared, format_throughput_bps, format_throughput_bps_shared,
    format_unix_date, format_unix_datetime, format_unix_time_hms_ms, write_bytes,
    write_elapsed_compact, write_throughput_bps,
};
pub use primitives::{EmptyState, HealthIndicator, LatencyBadge, MetricTile, SectionCard};
pub use theme::{
    AppearanceMode, DEFAULT_SEED_ARGB, KernelHealthState, LatencyBand, SEED_COLOR_PRESETS,
    ThemeSeedPreset, ThemeTokens, apply_theme, build_material_theme, format_hex_seed_color,
    init_ui_kit, is_dark_theme, parse_hex_seed_color, role_color, theme_tokens,
};

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{
        AppContext, Context, IntoElement, ParentElement, Render, Styled, TestAppContext, Window,
        div, px,
    };

    use super::*;

    struct UiKitShowcase {
        samples: Vec<TrafficDataPoint>,
        shared_samples: Arc<[TrafficDataPoint]>,
        shared_vec: Arc<Vec<TrafficDataPoint>>,
        normalized: Arc<NormalizedTrafficSeries>,
    }

    impl Render for UiKitShowcase {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .p(px(16.0))
                .child(
                    SectionCard::new()
                        .title("Overview")
                        .subtitle("Material 3 primitives & Canvas telemetry")
                        .header_trailing(HealthIndicator::new(KernelHealthState::Running))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .child(
                                    MetricTile::new("Download", format_throughput_bps(12_800))
                                        .value_role(gpui_material::theme::ColorRole::Primary),
                                )
                                .child(
                                    MetricTile::new("Upload", format_throughput_bps(4_096))
                                        .sublabel(format_duration_hms(252)),
                                )
                                .child(HealthIndicator::new(KernelHealthState::Starting))
                                .child(
                                    HealthIndicator::new(KernelHealthState::Fault).label("Error"),
                                )
                                .child(LatencyBadge::new(Some(42)))
                                .child(LatencyBadge::new(Some(240)))
                                .child(LatencyBadge::new(Some(650)))
                                .child(LatencyBadge::new(None)),
                        )
                        .child(TrafficChart::new(self.samples.clone()))
                        .child(
                            TrafficChart::from_shared(Arc::clone(&self.shared_samples))
                                .window(ChartWindow::FiveMinutes)
                                .height(px(96.0))
                                .show_peak_label(false),
                        )
                        .child(TrafficChart::from_arc_vec(Arc::clone(&self.shared_vec)))
                        .child(TrafficChart::from_slice(
                            &self.samples,
                            ChartWindow::OneMinute,
                        ))
                        .child(TrafficChart::from_normalized(Arc::clone(&self.normalized)))
                        .child(MiniSparkline::new(self.samples.clone()))
                        .child(MiniSparkline::from_shared(Arc::clone(&self.shared_samples)))
                        .child(MiniSparkline::from_iter_window(
                            self.samples.iter().copied(),
                            ChartWindow::OneMinute,
                        )),
                )
                .child(
                    EmptyState::new("No active rules", "Add a rule to inspect traffic.")
                        .action(HealthIndicator::new(KernelHealthState::Stopped)),
                )
        }
    }

    #[gpui::test]
    fn renders_all_primitives_and_toggles_light_to_dark_theme(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
            init_ui_kit(light, cx);
            cx.set_reduce_motion(true);
        });

        let samples = vec![
            TrafficDataPoint {
                up_bps: 1_024,
                down_bps: 8_192,
            },
            TrafficDataPoint {
                up_bps: 2_048,
                down_bps: 24_576,
            },
            TrafficDataPoint {
                up_bps: 4_096,
                down_bps: 16_384,
            },
        ];
        let shared_samples: Arc<[TrafficDataPoint]> = Arc::from(samples.as_slice());
        let shared_vec = Arc::new(samples.clone());
        let normalized = Arc::new(normalize_series(
            &samples,
            ChartWindow::OneMinute.sample_count(),
        ));

        let window = cx.add_window(|_window, _cx| UiKitShowcase {
            samples,
            shared_samples,
            shared_vec,
            normalized,
        });

        let light_surface = cx
            .update_window(window.into(), |_, window, cx| {
                let light_tokens = theme_tokens(cx);
                assert!(!light_tokens.is_dark);
                let _ = window.draw(cx);
                light_tokens.surface
            })
            .expect("light mode render pass must succeed");

        cx.update(|cx| {
            let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
            apply_theme(dark, cx);
        });
        cx.run_until_parked();

        let dark_surface = cx
            .update_window(window.into(), |_, window, cx| {
                let dark_tokens = theme_tokens(cx);
                assert!(dark_tokens.is_dark);
                let _ = window.draw(cx);
                dark_tokens.surface
            })
            .expect("dark mode render pass must succeed");

        assert_ne!(light_surface, dark_surface);
        assert_eq!(LatencyBadge::new(Some(42)).formatted_text(), "42 ms");
        assert_eq!(LatencyBadge::new(Some(0)).formatted_text(), "0 ms");
        assert_eq!(LatencyBadge::new(Some(65535)).formatted_text(), "65535 ms");
        assert_eq!(LatencyBadge::new(None).formatted_text(), "--");
        assert_eq!(
            LatencyBadge::new(None).formatted_shared_text().as_ref(),
            "--"
        );
        assert_eq!(
            LatencyBadge::new(Some(42)).formatted_shared_text().as_ref(),
            "42 ms"
        );

        // Verify theme_tokens fallback stays accurate even if gpui_material theme changes directly.
        cx.update(|cx| {
            let direct = build_material_theme(AppearanceMode::Light, Some(0xFF9C_413D), false);
            let expected = ThemeTokens::from_theme(&direct);
            gpui_material::set_material_theme(direct, cx);
            assert_eq!(theme_tokens(cx), expected);
        });
    }
}
