//! Kernel status and quick actions in the title bar.

use super::actions::copy_terminal_proxy;
use super::{
    AppShell, TopbarKernelAction, resolve_health_indicator_for_mode,
    resolve_health_tooltip_for_mode,
};
use crate::shell::nav::symbol_icon;
use gpui::prelude::FluentBuilder as _;
use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, div, px};
use gpui_material::{MenuItem, Text};
use gpui_material_symbols::Symbol;
use verve_core::RuntimeSlice;
use verve_ui_kit::{EditorialSplitButton, KernelHealthState, MorphLoader, ThemeTokens};

impl AppShell {
    pub(super) fn render_kernel_split_button(
        &self,
        runtime: &RuntimeSlice,
        compact: bool,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let service_mode_enabled = self.store.read(cx).settings().local.service_mode_enabled;
        let (resolved_health_state, resolved_health_label) =
            resolve_health_indicator_for_mode(runtime, service_mode_enabled);
        let is_busy = self.kernel_action_busy
            || self.alert_action_busy
            || runtime.kernel_transition.is_busy()
            || runtime.service_busy.is_some();
        let health_state = if is_busy {
            KernelHealthState::Starting
        } else {
            resolved_health_state
        };
        let health_label = resolved_health_label;
        // Calm Concept C split button: secondary_container background + small crisp status dot
        // (primary green when running, outline when stopped, warning when starting, small error
        // dot ONLY on fault — never a loud red top-bar alarm pill).
        let dot_color = match health_state {
            KernelHealthState::Running => tokens.primary,
            KernelHealthState::Starting => tokens.warning,
            KernelHealthState::Stopped => tokens.outline,
            KernelHealthState::Fault => tokens.error,
        };
        let running = runtime.kernel_running;
        let mixed_port = runtime.mixed_port;

        let weak_primary = cx.weak_entity();
        let weak_toggle = cx.weak_entity();
        let weak_restart = cx.weak_entity();
        let weak_exit_ip = cx.weak_entity();
        let store_copy = self.store.clone();
        let cmds_copy = self.commands.clone();
        let cmds_theme = self.commands.clone();
        let next_theme_mode = if tokens.is_dark { "light" } else { "dark" };
        let theme_label = if tokens.is_dark {
            rust_i18n::t!("settings.theme.light").into_owned()
        } else {
            rust_i18n::t!("settings.theme.dark").into_owned()
        };
        let theme_icon_symbol = if tokens.is_dark {
            Symbol::LIGHT_MODE
        } else {
            Symbol::DARK_MODE
        };

        let toggle_label = if running {
            rust_i18n::t!("overview.stop_kernel").into_owned()
        } else {
            rust_i18n::t!("overview.start_kernel").into_owned()
        };
        let toggle_symbol = if running {
            Symbol::STOP_CIRCLE
        } else {
            Symbol::PLAY_ARROW
        };

        let menu_items = vec![
            MenuItem::new("kernel-menu-toggle", toggle_label)
                .leading(move || symbol_icon(toggle_symbol).size(px(18.0)))
                .on_activate(move |window, cx| {
                    let action = if running {
                        TopbarKernelAction::Stop
                    } else {
                        TopbarKernelAction::Start
                    };
                    let _ = weak_toggle.update(cx, |shell, cx| {
                        shell.trigger_topbar_kernel_action(action, window, cx);
                    });
                }),
            MenuItem::new(
                "kernel-menu-restart",
                rust_i18n::t!("overview.restart_kernel").into_owned(),
            )
            .leading(|| symbol_icon(Symbol::RESTART_ALT).size(px(18.0)))
            .on_activate(move |window, cx| {
                let _ = weak_restart.update(cx, |shell, cx| {
                    shell.trigger_topbar_kernel_action(TopbarKernelAction::Restart, window, cx);
                });
            }),
            MenuItem::new(
                "kernel-menu-exit-ip",
                rust_i18n::t!("overview.status_bar.exit_ip_refresh").into_owned(),
            )
            .leading(|| symbol_icon(Symbol::MY_LOCATION).size(px(18.0)))
            .on_activate(move |window, cx| {
                let _ = weak_exit_ip.update(cx, |shell, cx| {
                    shell.trigger_topbar_exit_ip_lookup(window, cx);
                });
            }),
            MenuItem::new(
                "kernel-menu-copy-proxy",
                rust_i18n::t!("tray.copy_terminal_proxy").into_owned(),
            )
            .leading(|| symbol_icon(Symbol::TERMINAL).size(px(18.0)))
            .on_activate(move |_, cx| {
                copy_terminal_proxy(&store_copy, &cmds_copy, mixed_port, cx);
            }),
            MenuItem::new("kernel-menu-theme", theme_label)
                .leading(move || symbol_icon(theme_icon_symbol).size(px(18.0)))
                .on_activate(move |_, _| {
                    cmds_theme.set_theme_mode(next_theme_mode);
                }),
        ];

        let is_starting = matches!(health_state, KernelHealthState::Starting);
        let status_indicator = if is_starting {
            MorphLoader::new("verve-kernel-starting-loader", health_label.clone())
                .size(px(12.0))
                .color(dot_color)
                .into_any_element()
        } else {
            div()
                .size(px(8.0))
                .rounded_full()
                .flex_none()
                .bg(dot_color)
                .into_any_element()
        };

        let leading_content = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .when(compact, |row| row.min_w(px(20.0)))
            .gap(px(6.0))
            .child(status_indicator)
            .when(!compact, |row| {
                row.child(
                    Text::label_medium(health_label.clone())
                        .emphasized(true)
                        .color_override(tokens.on_secondary_container),
                )
            });

        let action_hint = if is_starting {
            None
        } else if running {
            Some(rust_i18n::t!("shell.health.click_to_restart").into_owned())
        } else {
            Some(rust_i18n::t!("shell.health.click_to_start").into_owned())
        };
        let split_tooltip = match (
            resolve_health_tooltip_for_mode(runtime, service_mode_enabled),
            action_hint,
        ) {
            (Some(detail), Some(hint)) => Some(format!("{detail}\n{hint}")),
            (Some(detail), None) => Some(detail),
            (None, Some(hint)) => Some(hint),
            (None, None) => None,
        };

        let split = EditorialSplitButton::new(
            "verve-kernel-split-btn",
            health_label,
            rust_i18n::t!("shell.kernel_more_actions").into_owned(),
            menu_items,
        )
        .leading_content(leading_content)
        .disabled(is_starting)
        .when_some(split_tooltip, |btn, tip| btn.tooltip(tip))
        .on_activate(move |window, cx| {
            if is_starting {
                return;
            }
            let action = if running {
                TopbarKernelAction::Restart
            } else {
                TopbarKernelAction::Start
            };
            let _ = weak_primary.update(cx, |shell, cx| {
                shell.trigger_topbar_kernel_action(action, window, cx);
            });
        });

        split.into_any_element()
    }
}
