//! Overview left column card: proxy mode + kernel controls, compact grouped switches,
//! and single-row terminal proxy quick-copy bar.

use gpui::{ClipboardItem, Context, FontWeight, ParentElement, Styled, div, px};
use gpui_material::{
    Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ButtonGroupVariant, ButtonVariant,
    ControlSize, Menu, MenuItem, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::kernel::ProxyMode;
use verve_core::{RuntimeSlice, SettingsSlice};
use verve_ui_kit::{SectionCard, SwitchGroup, SwitchRow, segmented_group, theme_tokens};

use crate::shell::nav::symbol_icon;

use super::OverviewView;
use super::terminal_proxy::{
    LOOPBACK_PROXY_HOST, TerminalShell, format_terminal_proxy_command, resolve_terminal_proxy_host,
};

impl OverviewView {
    pub(super) fn render_network_card(
        &self,
        runtime: &RuntimeSlice,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> SectionCard {
        let tokens = theme_tokens(cx);
        let selected_mode = match runtime.proxy_mode {
            ProxyMode::Rule => "rule",
            ProxyMode::Global => "global",
            ProxyMode::Direct => "direct",
        };

        let mode_commands = self.commands.clone();
        let mode_group = segmented_group(
            ButtonGroup::connected(
                "overview-proxy-mode",
                rust_i18n::t!("common.proxy_mode_label").into_owned(),
                [
                    ButtonGroupItem::new("rule", rust_i18n::t!("mode.rule").into_owned()),
                    ButtonGroupItem::new("global", rust_i18n::t!("mode.global").into_owned()),
                    ButtonGroupItem::new("direct", rust_i18n::t!("mode.direct").into_owned()),
                ],
            )
            .size(ControlSize::Small)
            .variant(ButtonGroupVariant::Connected)
            .selection(ButtonGroupSelection::SingleRequired, [selected_mode.into()])
            .on_change(move |selected, _, _| {
                if let Some(first) = selected.first() {
                    let mode = match first.as_ref() {
                        "global" => ProxyMode::Global,
                        "direct" => ProxyMode::Direct,
                        _ => ProxyMode::Rule,
                    };
                    mode_commands.set_proxy_mode(mode);
                }
            }),
        );

        let kernel_running = runtime.kernel_running;
        let lifecycle_busy = self.is_kernel_lifecycle_busy();
        let kernel_view = cx.weak_entity();
        let kernel_btn = if kernel_running {
            Button::new(
                "overview-kernel-toggle",
                rust_i18n::t!("overview.stop_kernel").into_owned(),
            )
            .size(ControlSize::Small)
            .variant(ButtonVariant::Outlined)
            .leading_icon(symbol_icon(Symbol::STOP))
        } else {
            Button::new(
                "overview-kernel-toggle",
                rust_i18n::t!("overview.start_kernel").into_owned(),
            )
            .size(ControlSize::Small)
            .variant(ButtonVariant::Filled)
            .leading_icon(symbol_icon(Symbol::PLAY_ARROW))
        }
        .loading(self.kernel_power_busy)
        .disabled(lifecycle_busy && !self.kernel_power_busy)
        .on_activate(move |window, cx| {
            let _ = kernel_view.update(cx, |this, cx| {
                this.toggle_kernel_power(window, cx);
            });
        });

        let restart_view = cx.weak_entity();
        let restart_btn = Button::new(
            "overview-kernel-restart",
            rust_i18n::t!("overview.restart_kernel").into_owned(),
        )
        .size(ControlSize::Small)
        .variant(ButtonVariant::FilledTonal)
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .loading(self.kernel_restart_busy)
        .disabled(!kernel_running || (lifecycle_busy && !self.kernel_restart_busy))
        .on_activate(move |window, cx| {
            let _ = restart_view.update(cx, |this, cx| {
                this.restart_kernel(window, cx);
            });
        });

        let sysproxy_requires_kernel = !kernel_running && !runtime.system_proxy_enabled;
        let sysproxy_view = cx.weak_entity();
        let mut sysproxy_row = SwitchRow::new(
            "overview-system-proxy",
            rust_i18n::t!("overview.system_proxy.title").into_owned(),
            runtime.system_proxy_enabled,
        )
        .disabled(self.sysproxy_toggling || sysproxy_requires_kernel)
        .on_change(move |enabled, window, cx| {
            let _ = sysproxy_view.update(cx, |this, cx| {
                this.set_system_proxy(enabled, window, cx);
            });
        });
        if sysproxy_requires_kernel {
            sysproxy_row = sysproxy_row
                .subtitle(rust_i18n::t!("overview.system_proxy.requires_kernel").into_owned());
        } else if runtime.sysproxy_guard_paused {
            sysproxy_row = sysproxy_row
                .subtitle(rust_i18n::t!("overview.system_proxy.guard_paused").into_owned());
        }

        let tun_view = cx.weak_entity();
        let tun_row = SwitchRow::new(
            "overview-tun-mode",
            rust_i18n::t!("overview.tun.title").into_owned(),
            runtime.tun_enabled,
        )
        .disabled(self.tun_toggling)
        .on_change(move |enabled, window, cx| {
            let _ = tun_view.update(cx, |this, cx| {
                this.set_tun_enabled(enabled, window, cx);
            });
        });

        let switch_group = SwitchGroup::new().row(sysproxy_row).row(tun_row);

        let active_shell = self.terminal_shell;
        let allow_lan = settings.syncable.allow_lan;
        let lan_ip = self.detected_lan_ip.as_deref();
        let active_host = resolve_terminal_proxy_host(allow_lan, self.terminal_use_lan, lan_ip);
        let terminal_cmd =
            format_terminal_proxy_command(active_shell, active_host, runtime.mixed_port);
        let copy_cmd = terminal_cmd.clone();
        let copy_commands = self.commands.clone();
        let copy_button = Tooltip::plain(
            "overview-terminal-proxy-tooltip",
            Button::new(
                "overview-terminal-proxy-copy",
                rust_i18n::t!("overview.terminal_proxy.copy").into_owned(),
            )
            .size(ControlSize::ExtraSmall)
            .variant(ButtonVariant::FilledTonal)
            .leading_icon(symbol_icon(Symbol::CONTENT_COPY))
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
            terminal_cmd.clone(),
        );

        let shell_menu_items: Vec<MenuItem> = TerminalShell::ALL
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

        let shell_picker = Menu::new(
            "overview-terminal-shell-menu",
            Button::new("overview-terminal-shell-trigger", active_shell.label())
                .size(ControlSize::ExtraSmall)
                .variant(ButtonVariant::Outlined)
                .leading_icon(symbol_icon(Symbol::TERMINAL))
                .trailing_icon(symbol_icon(Symbol::ARROW_DROP_DOWN)),
            shell_menu_items,
        );

        let mut terminal_row = div()
            .w_full()
            .pt(px(2.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(div().flex_none().child(shell_picker));

        if allow_lan && let Some(ip) = lan_ip.map(str::trim).filter(|ip| !ip.is_empty()) {
            let use_lan = self.terminal_use_lan;
            let host_view = cx.weak_entity();
            let host_label = if use_lan {
                rust_i18n::t!("overview.terminal_proxy.host_lan").into_owned()
            } else {
                rust_i18n::t!("overview.terminal_proxy.host_loopback").into_owned()
            };
            let host_tooltip = if use_lan {
                rust_i18n::t!(
                    "overview.terminal_proxy.switch_to_loopback",
                    host = LOOPBACK_PROXY_HOST
                )
                .into_owned()
            } else {
                rust_i18n::t!("overview.terminal_proxy.switch_to_lan", host = ip).into_owned()
            };
            let host_toggle = Tooltip::plain(
                "overview-terminal-host-tooltip",
                Button::new("overview-terminal-host-toggle", host_label)
                    .size(ControlSize::ExtraSmall)
                    .variant(if use_lan {
                        ButtonVariant::FilledTonal
                    } else {
                        ButtonVariant::Outlined
                    })
                    .leading_icon(symbol_icon(Symbol::LAN))
                    .on_activate(move |_, cx| {
                        let _ = host_view.update(cx, |this, cx| {
                            this.set_terminal_use_lan(!use_lan, cx);
                        });
                    }),
                host_tooltip,
            );
            terminal_row = terminal_row.child(div().flex_none().child(host_toggle));
        }

        let terminal_row = terminal_row
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_weight(FontWeight::NORMAL)
                    .text_color(tokens.on_surface_variant)
                    .child(terminal_cmd),
            )
            .child(div().flex_none().child(copy_button));

        SectionCard::new()
            .title(rust_i18n::t!("overview.network_card.title").into_owned())
            .full_height()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(mode_group)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_none()
                            .items_center()
                            .gap(px(6.0))
                            .child(kernel_btn)
                            .child(restart_btn),
                    ),
            )
            .child(switch_group)
            .child(terminal_row)
    }
}
