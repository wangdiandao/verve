//! Title bar layout, tab focus and active-pill measurements.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AccessibleAction, AnyElement, Context, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, Window,
    canvas, div, px,
};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt as _;
use gpui_material::foundation::{animate, current_material_theme};
use std::cell::RefCell;
use std::rc::Rc;

use super::navigation::route_index;
use super::{AppShell, TITLE_BAR_HEIGHT_PX};
use crate::shell::nav::route_registry;
use gpui_material::theme::{MotionKind, MotionSpeed};
use gpui_material::window_chrome::{CaptionButtonLabels, ChromePlatform, TitleBar, TitleBarColors};
use gpui_material::{Text, Tooltip};
use verve_core::RuntimeSlice;
use verve_ui_kit::{ThemeTokens, VerveLogoMark};

const TAB_COUNT: usize = route_registry().len();
const COMPACT_NAV_BREAKPOINT_PX: f32 = 840.0;
const COMPACT_BRAND_BREAKPOINT_PX: f32 = 900.0;
const COMPACT_SPLIT_BREAKPOINT_PX: f32 = 960.0;

pub(super) struct NavTabs {
    compact: bool,
    metrics: Rc<RefCell<NavPillMetrics>>,
    focus: Rc<[FocusHandle; TAB_COUNT]>,
}

impl NavTabs {
    pub(super) fn new(cx: &mut Context<AppShell>) -> Self {
        Self {
            compact: false,
            metrics: Rc::default(),
            focus: Rc::new(std::array::from_fn(|_| cx.focus_handle())),
        }
    }
}

fn tab_target(key: &str, index: usize) -> Option<usize> {
    match key {
        "enter" | "space" => Some(index),
        "left" => Some((index + TAB_COUNT - 1) % TAB_COUNT),
        "right" => Some((index + 1) % TAB_COUNT),
        "home" => Some(0),
        "end" => Some(TAB_COUNT - 1),
        _ => None,
    }
}

#[derive(Default)]
struct NavPillMetrics {
    locale: Option<crate::i18n::AppLocale>,
    compact: Option<bool>,
    track_origin_x: Option<f32>,
    tab_bounds: [Option<(f32, f32)>; TAB_COUNT],
    last_active_rect: Option<(f32, f32)>,
}

impl NavPillMetrics {
    fn sync_layout_key(&mut self, locale: crate::i18n::AppLocale, compact: bool) {
        if self.locale != Some(locale) || self.compact != Some(compact) {
            self.locale = Some(locale);
            self.compact = Some(compact);
            self.track_origin_x = None;
            self.tab_bounds = [None; TAB_COUNT];
            self.last_active_rect = None;
        }
    }

    fn active_rect(&self, index: usize) -> Option<(f32, f32)> {
        let track_x = self.track_origin_x?;
        let (tab_x, tab_w) = self.tab_bounds.get(index).copied().flatten()?;
        if !tab_w.is_finite() || tab_w <= 0.0 {
            return None;
        }
        Some(((tab_x - track_x).max(0.0), tab_w))
    }
}

impl AppShell {
    /// Returns `true` when the top navigation bar is in compact (icon-only) mode.
    pub fn is_compact_nav(&self) -> bool {
        self.tabs.compact
    }

    /// Toggles the top navigation bar between full (icon + label) and compact (icon-only) pills.
    pub fn toggle_compact_nav(&mut self, cx: &mut Context<Self>) {
        self.tabs.compact = !self.tabs.compact;
        cx.notify();
    }

    fn render_top_nav_pills(
        &self,
        compact: bool,
        tokens: &ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let reduced = cx.reduce_motion();
        let active_idx = route_index(self.active_route());
        {
            let mut metrics = self.tabs.metrics.borrow_mut();
            metrics.sync_layout_key(crate::i18n::current_locale(), compact);
        }
        let measured_active = self.tabs.metrics.borrow().active_rect(active_idx);

        let track_metrics = Rc::clone(&self.tabs.metrics);
        let track_measure_canvas = canvas(
            move |bounds, _, _| {
                let x = f32::from(bounds.origin.x);
                track_metrics.borrow_mut().track_origin_x = Some(x);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();

        let sliding_pill = measured_active.map(|(target_x, target_w)| {
            let (anim_x, anim_w) = if reduced {
                (target_x.max(0.0), target_w.max(24.0))
            } else {
                let theme = current_material_theme(window, cx);
                let pill_motion =
                    theme
                        .motion
                        .spec(MotionKind::Spatial, MotionSpeed::Default, false);
                (
                    animate("verve-nav-pill-x", target_x, pill_motion, window, cx).max(0.0),
                    animate("verve-nav-pill-w", target_w, pill_motion, window, cx).max(24.0),
                )
            };
            let pill = div()
                .id("verve-nav-active-pill")
                .absolute()
                .top(px(3.0))
                .bottom(px(3.0))
                .left(px(anim_x))
                .w(px(anim_w))
                .rounded_full()
                .bg(tokens.primary_container);
            #[cfg(any(test, feature = "test-support"))]
            let pill = pill.test_support();
            pill
        });

        let mut track = div()
            .id("verve-primary-nav")
            .role(Role::TabList)
            .aria_label(rust_i18n::t!("shell.primary_nav").into_owned())
            .relative()
            .overflow_hidden()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .p(px(3.0))
            .rounded_full()
            .bg(tokens.surface_container_high)
            .child(track_measure_canvas)
            .children(sliding_pill);

        for (idx, desc) in route_registry().iter().enumerate() {
            let route = desc.route;
            let active = route == self.active_route();
            let label: SharedString = route.localized_label().into();
            let weak_click = cx.weak_entity();
            let weak_a11y = cx.weak_entity();
            let weak_key = cx.weak_entity();

            let handles = self.tabs.focus.clone();
            let tab_focus = handles[idx].clone();
            let a11y_focus = tab_focus.clone();
            let icon = route.icon_for_state(active).size(px(16.0));

            let fg = if active {
                tokens.on_primary_container
            } else {
                tokens.on_surface_variant
            };
            // Fallback fill only on frame 0 before initial canvas measurement settles.
            let resting_bg = if active && measured_active.is_none() {
                tokens.primary_container
            } else {
                gpui::transparent_black()
            };
            let hover_bg = if active {
                resting_bg
            } else {
                tokens.surface_container_highest.opacity(0.65)
            };
            let hover_fg = if active {
                tokens.on_primary_container
            } else {
                tokens.on_surface
            };

            let item_metrics = Rc::clone(&self.tabs.metrics);
            let item_measure = canvas(
                move |bounds, window, _| {
                    let next = (f32::from(bounds.origin.x), f32::from(bounds.size.width));
                    let mut m = item_metrics.borrow_mut();
                    m.tab_bounds[idx] = Some(next);
                    if idx == active_idx {
                        let current_rect = m.active_rect(active_idx);
                        let rect_changed = match (m.last_active_rect, current_rect) {
                            (Some((px_x, px_w)), Some((nx_x, nx_w))) => {
                                (px_x - nx_x).abs() > 0.5 || (px_w - nx_w).abs() > 0.5
                            }
                            (None, Some(_)) => true,
                            _ => false,
                        };
                        if rect_changed {
                            m.last_active_rect = current_rect;
                            if window.is_visible() {
                                window.request_animation_frame();
                            }
                        }
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0();

            let item = div()
                .id(SharedString::from(format!("verve-nav-{}", desc.id)))
                .role(Role::Tab)
                .aria_label(label.clone())
                .aria_selected(active)
                .track_focus(&tab_focus)
                .relative()
                .h(px(34.0))
                .px(if compact { px(10.0) } else { px(8.0) })
                .rounded_full()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(4.0))
                .cursor_pointer()
                .bg(resting_bg)
                .text_color(fg)
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .active(|a| a.rounded(px(12.0)))
                .on_click(move |_, window, cx| {
                    let _ = weak_click.update(cx, |shell, cx| {
                        shell.navigate(route, window, cx);
                    });
                })
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    a11y_focus.focus(window, cx);
                    let _ = weak_a11y.update(cx, |shell, cx| {
                        shell.navigate(route, window, cx);
                    });
                })
                .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                    if ev.keystroke.modifiers.modified() {
                        return;
                    }

                    if let Some(index) = tab_target(ev.keystroke.key.as_str(), idx) {
                        if !matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                            handles[index].focus(window, cx);
                        }
                        let next_route = route_registry()[index].route;
                        let _ = weak_key.update(cx, |shell, cx| {
                            shell.navigate(next_route, window, cx);
                        });
                        cx.stop_propagation();
                    }
                })
                .child(item_measure)
                .child(icon)
                .when(!compact, |btn| {
                    btn.child(
                        Text::label_medium(label.clone())
                            .emphasized(active)
                            .color_override(fg),
                    )
                });

            #[cfg(any(test, feature = "test-support"))]
            let item = item.test_support();

            let nav_item = if compact {
                Tooltip::plain(
                    SharedString::from(format!("verve-nav-{}-tooltip", desc.id)),
                    item,
                    label,
                )
                .into_any_element()
            } else {
                item.into_any_element()
            };

            track = track.child(nav_item);
        }

        #[cfg(any(test, feature = "test-support"))]
        return track.test_support().into_any_element();

        #[cfg(not(any(test, feature = "test-support")))]
        track.into_any_element()
    }

    pub(super) fn render_top_nav_bar(
        &self,
        runtime: &RuntimeSlice,
        tokens: &ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let platform = ChromePlatform::current();
        let fullscreen = window.is_fullscreen();
        let show_traffic_light_inset = platform.uses_traffic_lights() && !fullscreen;
        let viewport_width = f32::from(window.viewport_size().width);

        let compact_nav = self.tabs.compact || viewport_width < COMPACT_NAV_BREAKPOINT_PX;
        let compact_brand = self.tabs.compact || viewport_width < COMPACT_BRAND_BREAKPOINT_PX;
        let compact_split = viewport_width < COMPACT_SPLIT_BREAKPOINT_PX;

        // `TitleBar::leading` adds 8px leading padding when no macOS traffic-light inset is shown,
        // so 10px here preserves the 18px editorial brand margin on Windows/Linux.
        let brand_slot = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .pl(if show_traffic_light_inset {
                px(8.0)
            } else {
                px(10.0)
            })
            .child(VerveLogoMark::new().id("verve-brand-emblem").size(px(32.0)))
            .when(!compact_brand, |slot| {
                slot.child(
                    Text::title_medium("Verve")
                        .emphasized(true)
                        .color_override(tokens.on_surface),
                )
            });

        let nav_pills = self.render_top_nav_pills(compact_nav, tokens, window, cx);
        let split_slot = div()
            .pl(px(12.0))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .child(self.render_kernel_split_button(runtime, compact_split, tokens, cx));

        TitleBar::new("verve-top-nav")
            .show_title(false)
            .height(px(TITLE_BAR_HEIGHT_PX))
            .colors(TitleBarColors {
                background: Some(tokens.surface),
                active_foreground: Some(tokens.on_surface),
                inactive_foreground: Some(tokens.on_surface),
                border: None,
            })
            .caption_labels(CaptionButtonLabels {
                minimize: rust_i18n::t!("shell.window.minimize").into_owned().into(),
                maximize: rust_i18n::t!("shell.window.maximize").into_owned().into(),
                restore: rust_i18n::t!("shell.window.restore").into_owned().into(),
                close: rust_i18n::t!("shell.window.close").into_owned().into(),
            })
            .leading(brand_slot)
            .center(nav_pills)
            .trailing(split_slot)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_navigation_and_tab_measurements_follow_the_registry() {
        for (index, tab) in route_registry().iter().enumerate() {
            assert_eq!(route_index(tab.route), index);
            assert_eq!(tab_target("enter", index), Some(index));
            assert_eq!(tab_target("space", index), Some(index));
            assert_eq!(tab_target("home", index), Some(0));
            assert_eq!(tab_target("end", index), Some(TAB_COUNT - 1));
            let next = tab_target("right", index).unwrap();
            assert_eq!(tab_target("left", next), Some(index));
        }
        assert_eq!(tab_target("left", 0), Some(TAB_COUNT - 1));
        assert_eq!(tab_target("right", TAB_COUNT - 1), Some(0));
        assert_eq!(tab_target("escape", 0), None);
    }

    #[test]
    fn compact_mode_invalidates_measured_positions() {
        let mut metrics = NavPillMetrics::default();
        let locale = crate::i18n::current_locale();
        metrics.sync_layout_key(locale, false);
        metrics.track_origin_x = Some(20.);
        metrics.tab_bounds[0] = Some((25., 44.));
        metrics.last_active_rect = metrics.active_rect(0);
        metrics.sync_layout_key(locale, false);
        assert_eq!(metrics.active_rect(0), Some((5., 44.)));
        metrics.sync_layout_key(locale, true);
        assert_eq!(metrics.active_rect(0), None);
        assert_eq!(metrics.last_active_rect, None);
    }
}
