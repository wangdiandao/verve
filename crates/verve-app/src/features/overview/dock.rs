//! Overview contextual bottom `FloatingActionDock`: quick proxy mode cycle pill,
//! Copy Terminal Proxy `EditorialSplitButton` (all 6 shells + optional LAN host switch),
//! on-demand Exit IP probe button, and Start/Restart Kernel primary quick action.

use gpui::{Anchor, ClipboardItem, Context, IntoElement, ParentElement, Styled, Window, div, px};
use gpui_material::{Button, ControlSize, MenuItem, Text, Tooltip};
use gpui_material_symbols::Symbol;
use verve_core::kernel::ProxyMode;
use verve_ui_kit::{
    DockDivider, EditorialSplitButton, FloatingActionDock, MorphLoader, theme_tokens,
};

use crate::shell::nav::symbol_icon;

use super::terminal_proxy::{
    LOOPBACK_PROXY_HOST, TerminalShell, format_terminal_proxy_command, resolve_terminal_proxy_host,
};
use super::{OverviewSnapshot, OverviewView, next_proxy_mode};

const COMPACT_DOCK_BREAKPOINT_PX: f32 = 820.0;

impl OverviewView {
    pub(super) fn render_floating_dock(
        &self,
        snapshot: &OverviewSnapshot<'_>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let runtime = snapshot.runtime;
        let settings = snapshot.settings;
        let compact = f32::from(window.viewport_size().width) < COMPACT_DOCK_BREAKPOINT_PX;

        let mode_label = match runtime.proxy_mode {
            ProxyMode::Rule => {
                if compact {
                    rust_i18n::t!("mode.rule").into_owned()
                } else {
                    rust_i18n::t!("tray.mode_rule").into_owned()
                }
            }
            ProxyMode::Global => {
                if compact {
                    rust_i18n::t!("mode.global").into_owned()
                } else {
                    rust_i18n::t!("tray.mode_global").into_owned()
                }
            }
            ProxyMode::Direct => {
                if compact {
                    rust_i18n::t!("mode.direct").into_owned()
                } else {
                    rust_i18n::t!("tray.mode_direct").into_owned()
                }
            }
        };
        let next_mode = next_proxy_mode(runtime.proxy_mode);
        let mode_commands = self.commands.clone();
        let mode_btn = Button::tonal("overview-dock-mode", mode_label)
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::TUNE))
            .on_activate(move |_, _| {
                mode_commands.set_proxy_mode(next_mode);
            });

        let active_shell = self.terminal_shell;
        let allow_lan = settings.syncable.allow_lan;
        let lan_ip = self.detected_lan_ip.as_deref();
        let active_host = resolve_terminal_proxy_host(allow_lan, self.terminal_use_lan, lan_ip);
        let terminal_cmd =
            format_terminal_proxy_command(active_shell, active_host, runtime.mixed_port);

        let mut shell_menu_items: Vec<MenuItem> = TerminalShell::ALL
            .into_iter()
            .map(|shell| {
                let view = cx.weak_entity();
                MenuItem::new(
                    format!("overview-terminal-shell-{}", shell.id_str()),
                    shell.label(),
                )
                .checked(active_shell == shell)
                .on_activate(move |_, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.set_terminal_shell(shell, cx);
                    });
                })
            })
            .collect();

        if allow_lan && let Some(ip) = lan_ip.map(str::trim).filter(|ip| !ip.is_empty()) {
            let use_lan = self.terminal_use_lan;
            let host_view = cx.weak_entity();
            let host_label = if use_lan {
                rust_i18n::t!(
                    "overview.terminal_proxy.switch_to_loopback",
                    host = LOOPBACK_PROXY_HOST
                )
                .into_owned()
            } else {
                rust_i18n::t!("overview.terminal_proxy.switch_to_lan", host = ip).into_owned()
            };
            shell_menu_items.push(
                MenuItem::new("overview-terminal-host-toggle", host_label)
                    .leading(|| symbol_icon(Symbol::LAN).size(px(18.0)))
                    .checked(use_lan)
                    .on_activate(move |_, cx| {
                        let _ = host_view.update(cx, |this, cx| {
                            this.set_terminal_use_lan(!use_lan, cx);
                        });
                    }),
            );
        }

        let tokens = theme_tokens(cx);
        let copy_label = if compact {
            active_shell.label().to_owned()
        } else {
            format!(
                "{} · {}",
                rust_i18n::t!("overview.terminal_proxy.copy"),
                active_shell.label()
            )
        };
        let copy_cmd = terminal_cmd.clone();
        let copy_commands = self.commands.clone();
        let split_leading = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .text_color(tokens.on_secondary_container)
            .child(symbol_icon(Symbol::TERMINAL).size(px(18.0)))
            .child(
                Text::label_large(copy_label.clone())
                    .emphasized(true)
                    .color_override(tokens.on_secondary_container),
            );
        let terminal_split = Tooltip::plain(
            "overview-terminal-proxy-tooltip",
            EditorialSplitButton::new(
                "overview-terminal-proxy-split",
                copy_label,
                rust_i18n::t!("overview.terminal_proxy.select_shell").into_owned(),
                shell_menu_items,
            )
            .height(px(40.0))
            .menu_anchor(Anchor::BottomRight)
            .leading_content(split_leading)
            .on_activate(move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_cmd.clone()));
                copy_commands.notify_info(
                    rust_i18n::t!(
                        "overview.terminal_proxy.copied",
                        shell = active_shell.label()
                    )
                    .into_owned(),
                );
            }),
            terminal_cmd,
        );

        let exit_view = cx.weak_entity();
        let exit_label = if compact {
            rust_i18n::t!("overview.status_bar.exit_ip").into_owned()
        } else {
            rust_i18n::t!("overview.status_bar.exit_ip_refresh").into_owned()
        };
        let exit_icon = if self.exit_ip_loading {
            MorphLoader::new("overview-dock-exit-ip-loader", exit_label.clone())
                .size(px(16.0))
                .into_any_element()
        } else {
            symbol_icon(Symbol::MY_LOCATION).into_any_element()
        };
        let exit_btn = Button::text("overview-dock-exit-ip", exit_label)
            .size(ControlSize::Small)
            .leading_icon(exit_icon)
            .disabled(self.exit_ip_loading)
            .on_activate(move |window, cx| {
                let _ = exit_view.update(cx, |this, cx| {
                    this.refresh_exit_ip(window, cx);
                });
            });

        let kernel_running = runtime.kernel_running;
        let kernel_busy = self.is_kernel_lifecycle_busy();
        let kernel_view = cx.weak_entity();
        let kernel_label = if kernel_running {
            rust_i18n::t!("overview.restart_kernel").into_owned()
        } else {
            rust_i18n::t!("overview.start_kernel").into_owned()
        };
        let kernel_icon = if kernel_busy {
            MorphLoader::new("overview-dock-kernel-loader", kernel_label.clone())
                .size(px(16.0))
                .into_any_element()
        } else if kernel_running {
            symbol_icon(Symbol::RESTART_ALT).into_any_element()
        } else {
            symbol_icon(Symbol::PLAY_ARROW).into_any_element()
        };
        let kernel_btn = Button::filled("overview-dock-kernel", kernel_label)
            .size(ControlSize::Small)
            .leading_icon(kernel_icon)
            .disabled(kernel_busy)
            .on_activate(move |window, cx| {
                let _ = kernel_view.update(cx, |this, cx| {
                    if kernel_running {
                        this.restart_kernel(window, cx);
                    } else {
                        this.toggle_kernel_power(window, cx);
                    }
                });
            });

        FloatingActionDock::new(
            "overview-floating-dock",
            rust_i18n::t!("overview.title").into_owned(),
        )
        .bottom_offset(px(14.0))
        .child(mode_btn)
        .child(DockDivider::new())
        .child(terminal_split)
        .child(exit_btn)
        .child(DockDivider::new())
        .child(kernel_btn)
    }
}
