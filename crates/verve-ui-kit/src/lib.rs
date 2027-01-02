//! Material 3 design system thin wrapper for Verve.
//!
//! Provides Material 3 theme setup, semantic status/latency tokens, formatting helpers,
//! stateless UI primitives, and GPU Canvas traffic visualizations with zero domain state.

#![warn(missing_docs)]

pub mod chart;
pub mod editorial;
pub mod format;
pub mod primitives;
pub mod rolling_number;
pub mod theme;

pub use chart::{
    ChartWindow, MiniSparkline, NormalizedTrafficSeries, TrafficChart, TrafficDataPoint,
    normalize_series, normalize_series_from_iter,
};
pub use editorial::{
    AnimatedChevron, AnimatedDisclosure, DisclosureReveal, DockDivider, EditorialHeader,
    EditorialSplitButton, EmptyCanvas, FloatingActionDock, HeroTogglePill, HeroToggleTone,
    ModeButtonGroup, ModeOption, MorphLoader, PageCanvas, PageLayout, SegmentedGroup,
    SegmentedPosition, SegmentedRow, SharedAxisTransition, SoftBurstEmblem, TonalPill,
    TonalPillTone, VerveLogoMark, WavyQuotaBar, editorial_collapsible, editorial_menu_style,
    lerp_hsla,
};
pub use format::{
    RelativeTimeLabels, format_bytes, format_bytes_shared, format_duration_hms,
    format_elapsed_compact, format_elapsed_compact_shared, format_relative_time,
    format_throughput_bps, format_throughput_bps_shared, format_unix_date, format_unix_datetime,
    format_unix_time_hms_ms, parse_rfc3339_unix_secs, redact_url, write_bytes,
    write_elapsed_compact, write_throughput_bps,
};
pub use gpui_base::ScrollbarHandle;
pub use gpui_material::theme::ContrastLevel;
pub use gpui_material::{
    Collapsible, CollapsibleColors, Scrollbar, ScrollbarAxis, ScrollbarColors, ScrollbarMode,
    ScrollbarPlacement, ScrollbarStyle, ToolbarExitDirection, ToolbarFling, ToolbarScrollBehavior,
    ToolbarScrollState,
};
pub use primitives::{LatencyBadge, LatencyDisplayState, SheetBody, SheetFooter, segmented_group};
pub use rolling_number::RollingThroughput;
pub use theme::{
    AppearanceMode, DEFAULT_SEED_ARGB, KernelHealthState, LatencyBand, SEED_COLOR_PRESETS,
    ThemeSeedPreset, ThemeTokens, UiDensity, apply_theme, build_material_theme,
    build_material_theme_with_density, build_material_theme_with_options, format_hex_seed_color,
    init_ui_kit, is_dark_theme, mono_font_family, parse_hex_seed_color, role_color, theme_tokens,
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
                    SheetBody::new()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .child(
                                    TonalPill::new(format_throughput_bps(12_800))
                                        .tone(TonalPillTone::Primary),
                                )
                                .child(
                                    TonalPill::new(format_duration_hms(252))
                                        .tone(TonalPillTone::Success)
                                        .leading_dot(true),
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
                    SheetFooter::new()
                        .child(TonalPill::new("Stopped").tone(TonalPillTone::Neutral)),
                )
                .child(EmptyCanvas::new("No active rules"))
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
        let testing = LatencyBadge::new(Some(42)).testing(true);
        assert_eq!(testing.formatted_text(), "…");
        assert_eq!(testing.formatted_shared_text().as_ref(), "…");
        assert_eq!(testing.band(), LatencyBand::Unavailable);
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

    #[gpui::test]
    fn segmented_group_shrink_wraps_connected_button_group(cx: &mut TestAppContext) {
        use std::cell::Cell;
        use std::rc::Rc;

        use gpui::{Pixels, canvas};
        use gpui_material::{ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ControlSize};

        cx.update(|cx| {
            let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
            init_ui_kit(dark, cx);
            cx.set_reduce_motion(true);
        });

        struct MeasureView {
            measured_width: Rc<Cell<Pixels>>,
        }

        impl Render for MeasureView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let measured = Rc::clone(&self.measured_width);
                let group = ButtonGroup::connected(
                    "test-seg",
                    "Mode",
                    [
                        ButtonGroupItem::new("rule", "Rule"),
                        ButtonGroupItem::new("global", "Global"),
                        ButtonGroupItem::new("direct", "Direct"),
                    ],
                )
                .size(ControlSize::Small)
                .selection(ButtonGroupSelection::SingleRequired, ["rule".into()]);

                div()
                    .w(px(800.0))
                    .h(px(64.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(div().child("Proxies"))
                    .child(
                        segmented_group(group).relative().child(
                            canvas(
                                move |bounds, _, _| {
                                    measured.set(bounds.size.width);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        ),
                    )
            }
        }

        let measured_width = Rc::new(Cell::new(px(0.0)));
        let measured_clone = Rc::clone(&measured_width);
        let window = cx.add_window(|_window, _cx| MeasureView {
            measured_width: measured_clone,
        });

        // Draw two frames so ButtonGroup's own canvas measurement settles.
        for _ in 0..3 {
            cx.update_window(window.into(), |_, window, cx| {
                window.refresh();
                let _ = window.draw(cx);
            })
            .expect("draw succeeds");
            cx.run_until_parked();
        }

        let w = f32::from(measured_width.get());
        assert!(
            w > 80.0 && w < 400.0,
            "expected shrink-wrapped ButtonGroup width in (80, 400), got {w}px"
        );
    }

    #[gpui::test]
    fn renders_editorial_sanctuary_primitives_in_light_and_dark_themes(cx: &mut TestAppContext) {
        use gpui_material::{Button, ControlSize, MenuItem, SemanticTone};

        cx.update(|cx| {
            let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
            init_ui_kit(light, cx);
            cx.set_reduce_motion(true);
        });

        struct EditorialShowcase {
            samples: Vec<TrafficDataPoint>,
        }

        impl Render for EditorialShowcase {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div()
                    .relative()
                    .size_full()
                    .child(
                        PageCanvas::new()
                            .child(
                                EditorialHeader::new("Editorial Sanctuary")
                                    .leading(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(VerveLogoMark::new().id("brand-logo-mark"))
                                            .child(
                                                SoftBurstEmblem::new("hero-emblem")
                                                    .health(KernelHealthState::Running),
                                            ),
                                    )
                                    .trailing(
                                        EditorialSplitButton::new(
                                            "hero-split",
                                            "Running",
                                            "More actions",
                                            [MenuItem::new("item-restart", "Restart")],
                                        )
                                        .tooltip("Kernel healthy"),
                                    ),
                            )
                            .child(
                                SharedAxisTransition::new("showcase-axis", 1).child(
                                    TrafficChart::new(self.samples.clone())
                                        .borderless(true)
                                        .height(px(118.0)),
                                ),
                            )
                            .child(
                                TrafficChart::new(Vec::new())
                                    .borderless(true)
                                    .height(px(96.0)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(14.0))
                                    .child(
                                        HeroTogglePill::new("sys-proxy", "System Proxy", true)
                                            .status_label("Active")
                                            .tone(HeroToggleTone::Primary),
                                    )
                                    .child(
                                        HeroTogglePill::new("tun-mode", "TUN", false)
                                            .status_label("Off")
                                            .tone(HeroToggleTone::Tertiary),
                                    ),
                            )
                            .child(
                                ModeButtonGroup::new(
                                    "routing-mode",
                                    "Routing Mode",
                                    [
                                        ModeOption::new("rule", "Rule"),
                                        ModeOption::new("global", "Global"),
                                        ModeOption::new("direct", "Direct"),
                                    ],
                                )
                                .selected("rule")
                                .track(true),
                            )
                            .child(AnimatedDisclosure::new("showcase-disclosure", true).child(
                                DisclosureReveal::new(
                                    "showcase-reveal",
                                    AnimatedChevron::new("showcase-chevron", true),
                                ),
                            ))
                            .child(
                                SegmentedGroup::new()
                                    .row(
                                        SegmentedRow::new().id("row-quota").child(
                                            WavyQuotaBar::new("quota-bar", "Quota")
                                                .value(0.37)
                                                .tone(SemanticTone::Default),
                                        ),
                                    )
                                    .row(
                                        SegmentedRow::new()
                                            .id("row-node")
                                            .clickable(true)
                                            .selected(true)
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(
                                                        MorphLoader::new(
                                                            "compact-loader",
                                                            "Probing",
                                                        )
                                                        .size(px(20.0)),
                                                    )
                                                    .child(
                                                        MorphLoader::new("full-loader", "Syncing")
                                                            .size(px(48.0))
                                                            .contained(true),
                                                    ),
                                            ),
                                    ),
                            )
                            .child(
                                EmptyCanvas::new("Direct mode active").action(
                                    Button::filled("switch-rule", "Switch to Rule")
                                        .size(ControlSize::Small),
                                ),
                            ),
                    )
                    .child(
                        FloatingActionDock::new("overview-dock", "Quick Actions")
                            .child(Button::tonal("dock-mode", "Rule").size(ControlSize::Small))
                            .child(DockDivider::new())
                            .child(Button::filled("dock-probe", "Probe").size(ControlSize::Small)),
                    )
            }
        }

        let samples = vec![
            TrafficDataPoint {
                up_bps: 1_024,
                down_bps: 16_384,
            },
            TrafficDataPoint {
                up_bps: 4_096,
                down_bps: 32_768,
            },
            TrafficDataPoint {
                up_bps: 2_048,
                down_bps: 24_576,
            },
        ];

        let window = cx.add_window(|_window, _cx| EditorialShowcase { samples });

        cx.update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
        })
        .expect("Editorial Sanctuary light draw must succeed");

        cx.update(|cx| {
            let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
            apply_theme(dark, cx);
        });
        cx.run_until_parked();

        cx.update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
        })
        .expect("Editorial Sanctuary dark draw must succeed");

        assert_eq!(SegmentedPosition::for_index(0, 1), SegmentedPosition::Only);
        assert_eq!(SegmentedPosition::for_index(0, 3), SegmentedPosition::First);
        assert_eq!(
            SegmentedPosition::for_index(1, 3),
            SegmentedPosition::Middle
        );
        assert_eq!(SegmentedPosition::for_index(2, 3), SegmentedPosition::Last);

        // Verify editorial menu style carries expressive shape and elevation tokens.
        let menu_style = editorial_menu_style();
        assert!(menu_style.shape.is_some());
        assert!(menu_style.shadow_elevation.is_some());
    }

    #[gpui::test]
    fn expressive_motion_primitives_render_with_motion_and_reduced_motion(cx: &mut TestAppContext) {
        use gpui_material::MenuItem;

        cx.update(|cx| {
            let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
            init_ui_kit(dark, cx);
            cx.set_reduce_motion(false);
        });

        struct MotionShowcase {
            direction: i8,
            step: usize,
            open: bool,
            health: KernelHealthState,
            selected: bool,
        }

        impl Render for MotionShowcase {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let tokens = theme_tokens(cx);
                div()
                    .relative()
                    .size_full()
                    .child(
                        SharedAxisTransition::new(("motion-axis", self.step), self.direction)
                            .fill_parent(true)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(12.0))
                                    .child(
                                        SoftBurstEmblem::new("motion-emblem").health(self.health),
                                    )
                                    .child(
                                        EditorialSplitButton::new(
                                            "motion-split",
                                            "Primary",
                                            "More",
                                            [MenuItem::new("act", "Action")],
                                        )
                                        .tooltip("Split tip"),
                                    )
                                    .child(
                                        ModeButtonGroup::new(
                                            "motion-mode",
                                            "Mode",
                                            [
                                                ModeOption::new("a", "Alpha"),
                                                ModeOption::new("b", "Beta"),
                                            ],
                                        )
                                        .selected("a")
                                        .track(false),
                                    )
                                    .child(
                                        ModeButtonGroup::new(
                                            "motion-mode-tinted",
                                            "Tinted",
                                            [
                                                ModeOption::new("x", "One"),
                                                ModeOption::new("y", "Two"),
                                            ],
                                        )
                                        .selected("x")
                                        .track_color(Some(tokens.surface_container_high)),
                                    )
                                    .child(
                                        SegmentedGroup::new().row(
                                            SegmentedRow::new()
                                                .id("motion-seg-row")
                                                .selected(self.selected)
                                                .expanded(self.open)
                                                .on_click(|_, _| {})
                                                .child(AnimatedChevron::new(
                                                    "motion-chev",
                                                    self.open,
                                                )),
                                        ),
                                    )
                                    .child(
                                        AnimatedDisclosure::new("motion-disc", self.open).child(
                                            DisclosureReveal::new(
                                                "motion-reveal",
                                                WavyQuotaBar::new("motion-quota", "Quota")
                                                    .value(0.5)
                                                    .animate_wave(self.selected),
                                            ),
                                        ),
                                    )
                                    .child(HeroTogglePill::new(
                                        "motion-hero-pill",
                                        "TUN",
                                        self.selected,
                                    )),
                            ),
                    )
                    .child(
                        FloatingActionDock::new(("motion-dock", self.step), "Actions")
                            .child(TonalPill::new("Ready")),
                    )
            }
        }

        let window = cx.add_window(|_window, _cx| MotionShowcase {
            direction: 1,
            step: 0,
            open: false,
            health: KernelHealthState::Stopped,
            selected: false,
        });

        // Draw initial frame, then transition states with Expressive springs active.
        for (direction, step, open, health, selected) in [
            (1, 0, false, KernelHealthState::Stopped, false),
            (1, 1, true, KernelHealthState::Starting, true),
            (-1, 2, true, KernelHealthState::Running, true),
            (0, 3, false, KernelHealthState::Running, false),
        ] {
            window
                .update(cx, |view, window, _cx| {
                    view.direction = direction;
                    view.step = step;
                    view.open = open;
                    view.health = health;
                    view.selected = selected;
                    window.refresh();
                })
                .expect("motion showcase update must succeed");
            cx.update_window(window.into(), |_, window, cx| {
                let _ = window.draw(cx);
                let _ = window.draw(cx);
            })
            .expect("expressive motion draw must succeed");
        }

        // Verify reduce_motion snaps cleanly without panicking.
        cx.update(|cx| cx.set_reduce_motion(true));
        window
            .update(cx, |view, window, _cx| {
                view.step = 4;
                view.open = true;
                window.refresh();
            })
            .expect("reduced motion update must succeed");
        cx.update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
        })
        .expect("reduced motion draw must succeed");
    }

    #[gpui::test]
    fn material_scrollbar_renders_for_scroll_uniform_and_virtual_handles(cx: &mut TestAppContext) {
        use std::time::Duration;

        use gpui::{
            InteractiveElement, ScrollHandle, StatefulInteractiveElement, UniformListScrollHandle,
        };
        use gpui_base::VirtualListScrollHandle;

        cx.update(|cx| {
            let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
            init_ui_kit(light, cx);
            cx.set_reduce_motion(false);
            let motion = gpui_material::foundation::project_base_theme(
                gpui_material::material_theme(cx),
                cx,
            )
            .scrollbar
            .motion();
            assert!(motion.enter() > Duration::ZERO);
            assert!(motion.exit() > Duration::ZERO);
            assert!(motion.expand() > Duration::ZERO);

            cx.set_reduce_motion(true);
            let reduced = gpui_material::foundation::project_base_theme(
                gpui_material::material_theme(cx),
                cx,
            )
            .scrollbar
            .motion();
            assert_eq!(reduced.enter(), Duration::ZERO);
            assert_eq!(reduced.exit(), Duration::ZERO);
            assert_eq!(reduced.expand(), Duration::ZERO);
        });

        struct ScrollbarShowcase {
            scroll: ScrollHandle,
            uniform: UniformListScrollHandle,
            virtual_list: VirtualListScrollHandle,
        }

        impl Render for ScrollbarShowcase {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div()
                    .relative()
                    .w(px(360.0))
                    .h(px(240.0))
                    .child(
                        div()
                            .id("scroll-viewport")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(div().w_full().h(px(900.0))),
                    )
                    .child(
                        Scrollbar::vertical("showcase-scroll-bar", &self.scroll)
                            .mode(ScrollbarMode::Always),
                    )
                    .child(Scrollbar::vertical("showcase-uniform-bar", &self.uniform))
                    .child(Scrollbar::vertical(
                        "showcase-virtual-bar",
                        &self.virtual_list,
                    ))
            }
        }

        let window = cx.add_window(|_window, _cx| ScrollbarShowcase {
            scroll: ScrollHandle::new(),
            uniform: UniformListScrollHandle::new(),
            virtual_list: VirtualListScrollHandle::new(),
        });

        cx.update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
        })
        .expect("light Material scrollbar draw must succeed");

        cx.update(|cx| {
            let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
            apply_theme(dark, cx);
        });
        cx.run_until_parked();

        cx.update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
        })
        .expect("dark Material scrollbar draw must succeed");
    }

    #[gpui::test]
    fn upgraded_expressive_primitives_crossfade_scroll_and_collapse(cx: &mut TestAppContext) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        use gpui::{Entity, ScrollHandle};
        use gpui_material::{Button, ControlSize};

        cx.update(|cx| {
            let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
            init_ui_kit(light, cx);
            cx.set_reduce_motion(false);
        });

        let clicked = Arc::new(AtomicBool::new(false));
        let clicked_for_view = Arc::clone(&clicked);

        struct UpgradedShowcase {
            delay_ms: Option<u16>,
            testing: bool,
            open: bool,
            scroll: ScrollHandle,
            toolbar_scroll: Entity<ToolbarScrollState>,
            clicked: Arc<AtomicBool>,
        }

        impl Render for UpgradedShowcase {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let clicked_flag = Arc::clone(&self.clicked);
                div()
                    .relative()
                    .w(px(640.0))
                    .h(px(480.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .child(
                                LatencyBadge::new(self.delay_ms)
                                    .testing(self.testing)
                                    .id("interactive-latency-badge")
                                    .tooltip("Click to probe")
                                    .on_click(move |_, _| {
                                        clicked_flag.store(true, Ordering::SeqCst);
                                    }),
                            )
                            .child(
                                editorial_collapsible(
                                    "showcase-collapsible",
                                    "Advanced options",
                                    self.open,
                                )
                                .content(div().child("Collapsible body")),
                            )
                            .child(
                                EmptyCanvas::new("Empty state")
                                    .id("showcase-empty")
                                    .icon(div().size(px(24.0)))
                                    .action(
                                        Button::filled("empty-primary", "Primary")
                                            .size(ControlSize::Small),
                                    )
                                    .secondary_action(
                                        Button::text("empty-secondary", "Secondary")
                                            .size(ControlSize::Small),
                                    ),
                            ),
                    )
                    .child(
                        FloatingActionDock::new("scroll-dock", "Scroll Actions")
                            .track_scroll(&self.scroll)
                            .scroll_state(&self.toolbar_scroll)
                            .scroll_behavior(ToolbarScrollBehavior {
                                exit_direction: Some(ToolbarExitDirection::Bottom),
                                ..Default::default()
                            })
                            .child(Button::filled("dock-act", "Go").size(ControlSize::Small)),
                    )
            }
        }

        let window = cx.add_window(|_window, cx| UpgradedShowcase {
            delay_ms: None,
            testing: true,
            open: false,
            scroll: ScrollHandle::new(),
            toolbar_scroll: cx.new(|_| ToolbarScrollState::new()),
            clicked: clicked_for_view,
        });

        // Transition LatencyBadge from testing -> measured Good -> Fair and toggle Collapsible.
        for (delay_ms, testing, open) in [
            (None, true, false),
            (Some(42), false, true),
            (Some(280), false, false),
        ] {
            window
                .update(cx, |view, window, _| {
                    view.delay_ms = delay_ms;
                    view.testing = testing;
                    view.open = open;
                    window.refresh();
                })
                .expect("update succeeds");
            cx.update_window(window.into(), |_, window, cx| {
                let _ = window.draw(cx);
                let _ = window.draw(cx);
            })
            .expect("draw succeeds");
        }

        // Verify lerp_hsla endpoints and midpoint.
        let tokens = cx.read(theme_tokens);
        assert_eq!(
            lerp_hsla(tokens.surface, tokens.primary, 0.0),
            tokens.surface
        );
        assert_eq!(
            lerp_hsla(tokens.surface, tokens.primary, 1.0),
            tokens.primary
        );
        let mid = lerp_hsla(tokens.surface, tokens.primary, 0.5);
        assert_ne!(mid, tokens.surface);
        assert_ne!(mid, tokens.primary);

        // Verify reduce_motion path snaps cleanly.
        cx.update(|cx| cx.set_reduce_motion(true));
        window
            .update(cx, |view, window, _| {
                view.delay_ms = Some(600);
                view.open = true;
                window.refresh();
            })
            .expect("reduced motion update succeeds");
        cx.update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
        })
        .expect("reduced motion draw succeeds");
    }

    #[gpui::test]
    fn mode_button_group_does_not_oscillate_during_horizontal_resize(cx: &mut TestAppContext) {
        use gpui::{ElementId, SharedString, size};
        use gpui_material::ControlSize;

        cx.update(|cx| {
            let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
            init_ui_kit(light, cx);
            // Keep motion enabled to mirror real desktop rendering.
            cx.set_reduce_motion(false);
        });

        struct SettingsTabsHarness {
            count_suffix: SharedString,
        }

        impl Render for SettingsTabsHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let first_label = format!("网络与接管{}", self.count_suffix);
                let switcher = ModeButtonGroup::new(
                    "settings-category-tabs",
                    "设置分类",
                    [
                        ModeOption::new("network", first_label).icon(|| div().size(px(16.0))),
                        ModeOption::new("kernel", "内核与覆写").icon(|| div().size(px(16.0))),
                        ModeOption::new("general", "常规与外观").icon(|| div().size(px(16.0))),
                        ModeOption::new("maintenance", "数据与维护").icon(|| div().size(px(16.0))),
                    ],
                )
                .size(ControlSize::Small)
                .selected("network");

                div().size_full().child(
                    PageCanvas::new().child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .justify_center()
                            .pt(px(4.0))
                            .child(switcher),
                    ),
                )
            }
        }

        let window = cx.open_window(size(px(1080.0), px(640.0)), |_window, _cx| {
            SettingsTabsHarness {
                count_suffix: SharedString::new_static(""),
            }
        });

        let group_id = ElementId::from("settings-category-tabs");
        let overflow_id = ElementId::from((group_id.clone(), "overflow"));
        let tab_ids: Vec<ElementId> = ["network", "kernel", "general", "maintenance"]
            .into_iter()
            .map(|slug| ElementId::from((group_id.clone(), SharedString::from(slug))))
            .collect();

        for scale in [1.0_f32, 1.25_f32, 1.5_f32, 1.75_f32] {
            cx.update_window(window.into(), |_, window, cx| {
                window.set_scale_factor(scale);
                let _ = window.draw(cx);
            })
            .expect("set scale factor");

            // Sweep window width down then up by 1px increments across odd/even logical widths.
            let widths = (760..=820).rev().chain(761..=820).chain(900..=920);
            for w in widths {
                cx.simulate_window_resize(window.into(), size(px(w as f32), px(640.0)));
                for frame in 0..3 {
                    cx.update_window(window.into(), |_, window, cx| {
                        let _ = window.draw(cx);
                        let overflow = gpui_base::test_support::find(window, &[], &overflow_id);
                        let visible_tabs = tab_ids
                            .iter()
                            .filter(|id| gpui_base::test_support::find(window, &[], id).is_some())
                            .count();
                        assert!(
                            overflow.is_none() && visible_tabs == 4,
                            "ModeButtonGroup collapsed unexpectedly at scale={scale}, width={w}px, frame={frame} (overflow={}, visible_tabs={visible_tabs})",
                            overflow.is_some(),
                        );
                    })
                    .expect("draw succeeds");
                    cx.run_until_parked();
                }
            }
        }

        // Verify narrow-width overflow recovers cleanly to all 4 tabs and stays stable when resized.
        cx.update_window(window.into(), |_, window, cx| {
            window.set_scale_factor(1.5);
            let _ = window.draw(cx);
        })
        .expect("set 1.5 scale");
        cx.simulate_window_resize(window.into(), size(px(420.0), px(640.0)));
        for _ in 0..3 {
            cx.update_window(window.into(), |_, window, cx| {
                let _ = window.draw(cx);
            })
            .expect("narrow draw");
            cx.run_until_parked();
        }
        // Widening to an intermediate width that still cannot fit all 4 tabs must not
        // prematurely flash all 4 tabs on any frame (bounded shrink-wrap probing in 0.5.3).
        cx.simulate_window_resize(window.into(), size(px(450.0), px(640.0)));
        for frame in 0..3 {
            cx.update_window(window.into(), |_, window, cx| {
                let _ = window.draw(cx);
                let visible_tabs = tab_ids
                    .iter()
                    .filter(|id| gpui_base::test_support::find(window, &[], id).is_some())
                    .count();
                assert!(
                    visible_tabs < 4,
                    "ModeButtonGroup prematurely flashed all 4 tabs at intermediate width=450px on frame={frame}",
                );
            })
            .expect("intermediate draw");
            cx.run_until_parked();
        }
        for w in 780..=790 {
            cx.simulate_window_resize(window.into(), size(px(w as f32), px(640.0)));
            for frame in 0..3 {
                cx.update_window(window.into(), |_, window, cx| {
                    let _ = window.draw(cx);
                    let overflow = gpui_base::test_support::find(window, &[], &overflow_id);
                    let visible_tabs = tab_ids
                        .iter()
                        .filter(|id| gpui_base::test_support::find(window, &[], id).is_some())
                        .count();
                    assert!(
                        overflow.is_none() && visible_tabs == 4,
                        "ModeButtonGroup failed to stay expanded after narrow->wide recovery at width={w}px, frame={frame}",
                    );
                })
                .expect("recovery draw");
                cx.run_until_parked();
            }
        }

        // Verify dynamic label growth invalidates the cached slot width without collapsing.
        window
            .update(cx, |view, window, cx| {
                view.count_suffix = SharedString::new_static(" (12345)");
                cx.notify();
                window.refresh();
            })
            .expect("update dynamic label");
        for frame in 0..3 {
            cx.update_window(window.into(), |_, window, cx| {
                let _ = window.draw(cx);
                let overflow = gpui_base::test_support::find(window, &[], &overflow_id);
                let visible_tabs = tab_ids
                    .iter()
                    .filter(|id| gpui_base::test_support::find(window, &[], id).is_some())
                    .count();
                assert!(
                    overflow.is_none() && visible_tabs == 4,
                    "ModeButtonGroup collapsed after dynamic label growth on frame={frame}",
                );
            })
            .expect("dynamic label draw");
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn ui_density_scales_material_theme_and_verve_containers(cx: &mut TestAppContext) {
        use gpui::{ElementId, size};

        assert_eq!(
            UiDensity::from_config_str(" COMPACT "),
            Some(UiDensity::Compact)
        );
        assert_eq!(
            UiDensity::from_config_str("standard"),
            Some(UiDensity::Standard)
        );
        assert_eq!(
            UiDensity::from_config_str("Comfortable"),
            Some(UiDensity::Comfortable)
        );
        assert_eq!(UiDensity::from_config_str("invalid"), None);

        cx.update(|cx| {
            let theme = build_material_theme_with_density(
                AppearanceMode::Light,
                Some(DEFAULT_SEED_ARGB),
                false,
                UiDensity::Standard,
            );
            init_ui_kit(theme, cx);
            cx.set_reduce_motion(true);
        });

        struct DensityProbe;

        impl Render for DensityProbe {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().size_full().child(
                    PageCanvas::new()
                        .child(HeroTogglePill::new("density-hero", "TUN", false))
                        .child(
                            SegmentedGroup::new().row(
                                SegmentedRow::new()
                                    .id("density-row")
                                    .child(div().h(px(20.0)).child("Row")),
                            ),
                        ),
                )
            }
        }

        let window = cx.open_window(size(px(900.0), px(600.0)), |_window, _cx| DensityProbe);
        let row_id = ElementId::from("density-row");
        let hero_id = ElementId::from("density-hero");

        let mut measure = |density: UiDensity| -> (f32, f32) {
            cx.update(|cx| {
                let theme = build_material_theme_with_density(
                    AppearanceMode::Light,
                    Some(DEFAULT_SEED_ARGB),
                    false,
                    density,
                );
                assert_eq!(theme.layout.density, density.to_material_density());
                apply_theme(theme, cx);
            });
            cx.update_window(window.into(), |_, window, cx| {
                window.refresh();
                let _ = window.draw(cx);
                let row_h = f32::from(
                    gpui_base::test_support::find(window, &[], &row_id)
                        .expect("density-row rendered")
                        .bounds()
                        .size
                        .height,
                );
                let hero_h = f32::from(
                    gpui_base::test_support::find(window, &[], &hero_id)
                        .expect("density-hero rendered")
                        .bounds()
                        .size
                        .height,
                );
                (row_h, hero_h)
            })
            .expect("measure draw")
        };

        let (compact_row, compact_hero) = measure(UiDensity::Compact);
        let (standard_row, standard_hero) = measure(UiDensity::Standard);
        let (comfortable_row, comfortable_hero) = measure(UiDensity::Comfortable);

        assert!(
            compact_row < standard_row && standard_row < comfortable_row,
            "SegmentedRow height must increase with density: compact={compact_row}, standard={standard_row}, comfortable={comfortable_row}"
        );
        assert!(
            compact_hero < standard_hero && standard_hero < comfortable_hero,
            "HeroTogglePill height must increase with density: compact={compact_hero}, standard={standard_hero}, comfortable={comfortable_hero}"
        );
    }

    #[gpui::test]
    fn single_line_text_and_tonal_pill_fit_cleanly_at_fractional_dpi(cx: &mut TestAppContext) {
        use gpui::{ElementId, size};
        use gpui_material::Text;

        cx.update(|cx| {
            let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
            init_ui_kit(light, cx);
            cx.set_reduce_motion(true);
        });

        struct FractionalDpiTextProbe;

        impl Render for FractionalDpiTextProbe {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div()
                    .w(px(640.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(TonalPill::new("服务就绪").leading_dot(true))
                            .child(Text::label_large(" · 代理").id("natural-route-label")),
                    )
                    .child(
                        div().w(px(120.0)).min_w_0().child(
                            Text::body_medium(
                                "very-long-proxy-node-name-that-must-truncate-to-container",
                            )
                            .id("constrained-truncate-label")
                            .truncate_to_container(),
                        ),
                    )
                    .child(
                        div().w(px(360.0)).min_w_0().child(
                            Text::title_medium("香港 01 · IPLC")
                                .id("spacious-truncate-label")
                                .emphasized(true)
                                .truncate_to_container(),
                        ),
                    )
            }
        }

        let window = cx.open_window(size(px(640.0), px(240.0)), |_, _| FractionalDpiTextProbe);
        let natural_id = ElementId::from("natural-route-label");
        let constrained_id = ElementId::from("constrained-truncate-label");
        let spacious_id = ElementId::from("spacious-truncate-label");

        for scale in [1.0_f32, 1.25_f32, 1.5_f32, 1.75_f32] {
            cx.update_window(window.into(), |_, window, cx| {
                window.set_scale_factor(scale);
                window.refresh();
                let _ = window.draw(cx);

                let natural_w = f32::from(
                    gpui_base::test_support::find(window, &[], &natural_id)
                        .expect("natural-route-label rendered")
                        .bounds()
                        .size
                        .width,
                );
                let constrained_w = f32::from(
                    gpui_base::test_support::find(window, &[], &constrained_id)
                        .expect("constrained-truncate-label rendered")
                        .bounds()
                        .size
                        .width,
                );
                let spacious_w = f32::from(
                    gpui_base::test_support::find(window, &[], &spacious_id)
                        .expect("spacious-truncate-label rendered")
                        .bounds()
                        .size
                        .width,
                );

                assert!(
                    natural_w > 0.0,
                    "natural single-line text width must be positive at scale={scale}, got {natural_w}"
                );
                assert!(
                    constrained_w > 0.0 && constrained_w <= 120.5,
                    "constrained truncate_to_container must stay within 120px cap at scale={scale}, got {constrained_w}"
                );
                assert!(
                    spacious_w > 0.0 && spacious_w <= 360.5,
                    "spacious truncate_to_container must render cleanly at scale={scale}, got {spacious_w}"
                );
            })
            .expect("fractional DPI text draw");
        }
    }

    #[gpui::test]
    fn mode_button_group_sliding_indicator_handles_hover_switch_cleanly(cx: &mut TestAppContext) {
        use gpui::{ElementId, Modifiers, SharedString, VisualTestContext, size};
        use gpui_material::ControlSize;
        use std::time::Duration;

        cx.update(|cx| {
            let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
            gpui_material::init(dark, cx);
            cx.set_reduce_motion(false);
        });

        struct SlidingHoverHarness {
            selected: SharedString,
        }

        impl Render for SlidingHoverHarness {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let view = cx.weak_entity();
                let switcher = ModeButtonGroup::new(
                    "activity-tabs-hover-test",
                    "Activity tabs",
                    [
                        ModeOption::new("connections", "连接"),
                        ModeOption::new("rules", "规则 · 9816"),
                        ModeOption::new("logs", "日志"),
                    ],
                )
                .size(ControlSize::Small)
                .selected(self.selected.clone())
                .on_change(move |next, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.selected = next;
                        cx.notify();
                    });
                });

                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(switcher)
            }
        }

        let window = cx.open_window(size(px(720.0), px(200.0)), |_window, _cx| {
            SlidingHoverHarness {
                selected: SharedString::new_static("connections"),
            }
        });
        let mut vcx = VisualTestContext::from_window(window.into(), cx);

        let rules_id = ElementId::from((
            ElementId::from("activity-tabs-hover-test"),
            SharedString::new_static("rules"),
        ));

        let mut rules_center = None;
        for _ in 0..3 {
            vcx.update_window(window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
                rules_center = gpui_base::test_support::find(window, &[], &rules_id)
                    .map(|node| node.bounds().center());
            })
            .expect("initial draw");
            vcx.run_until_parked();
        }
        let target = rules_center.expect("rules tab bounds must be measurable");

        // Hover over the unselected "rules" segment, then click to trigger the sliding indicator
        // transition while keeping the cursor hovered over "rules".
        vcx.simulate_mouse_move(target, None, Modifiers::default());
        for _ in 0..6 {
            vcx.background_executor
                .advance_clock(Duration::from_millis(16));
            vcx.update_window(window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .expect("hover draw");
            vcx.run_until_parked();
        }

        vcx.simulate_click(target, Modifiers::default());
        vcx.simulate_mouse_move(target, None, Modifiers::default());
        let mut mid_flight_quads = 0usize;
        for _ in 0..15 {
            vcx.background_executor
                .advance_clock(Duration::from_millis(16));
            vcx.update_window(window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
                mid_flight_quads = mid_flight_quads.max(window.painted_quads().len());
            })
            .expect("sliding transition draw");
            vcx.run_until_parked();
        }

        assert!(
            mid_flight_quads >= 2,
            "sliding indicator and track quads must render cleanly during hovered transition"
        );
        let final_selected = window
            .read_with(&vcx, |view, _| view.selected.clone())
            .expect("read selected");
        assert_eq!(final_selected.as_ref(), "rules");
    }

    #[gpui::test]
    fn latency_badge_four_states_and_stale_dimming_render_cleanly(cx: &mut TestAppContext) {
        use gpui::{VisualTestContext, size};
        let untested = LatencyBadge::new(None);
        assert_eq!(untested.band(), LatencyBand::Unavailable);
        assert_eq!(untested.formatted_text(), "--");
        assert!(!untested.is_stale());

        let measured = LatencyBadge::new(None)
            .state(LatencyDisplayState::Measured(42))
            .stale(true);
        assert_eq!(measured.band(), LatencyBand::Good);
        assert_eq!(measured.formatted_text(), "42 ms");
        assert!(measured.is_stale());

        let timeout = LatencyBadge::new(None).state(LatencyDisplayState::Timeout("Timeout".into()));
        assert_eq!(timeout.band(), LatencyBand::Timeout);
        assert_eq!(timeout.formatted_text(), "Timeout");

        let error = LatencyBadge::new(None).state(LatencyDisplayState::Error("Error".into()));
        assert_eq!(error.band(), LatencyBand::Error);
        assert_eq!(error.formatted_text(), "Error");

        struct FourStateBadgesView;
        impl Render for FourStateBadgesView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(LatencyBadge::new(None).id("badge-untested"))
                    .child(
                        LatencyBadge::new(None)
                            .state(LatencyDisplayState::Measured(42))
                            .stale(true)
                            .id("badge-stale"),
                    )
                    .child(
                        LatencyBadge::new(None)
                            .state(LatencyDisplayState::Timeout("Timeout".into()))
                            .id("badge-timeout"),
                    )
                    .child(
                        LatencyBadge::new(None)
                            .state(LatencyDisplayState::Error("Error".into()))
                            .id("badge-error"),
                    )
            }
        }

        cx.update(|cx| {
            let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
            init_ui_kit(dark, cx);
        });
        let window = cx.open_window(size(px(480.0), px(120.0)), |_window, _cx| {
            FourStateBadgesView
        });
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
            for id in [
                "badge-untested",
                "badge-stale",
                "badge-timeout",
                "badge-error",
            ] {
                assert!(
                    gpui_base::test_support::find(window, &[], &gpui::ElementId::from(id))
                        .is_some(),
                    "expected LatencyBadge `{id}` to render"
                );
            }
        })
        .expect("four-state LatencyBadge window must render cleanly");
    }
}
