//! Overview sculptural takeover controls (`HeroTogglePill` for System Proxy & TUN Mode),
//! Material 3 Expressive connected `ModeButtonGroup` (`Rule` / `Global` / `Direct`), and
//! inline Terminal Proxy quick-copy `EditorialSplitButton` (all 6 shells + optional LAN host).

use gpui::{Anchor, ClipboardItem, Context, IntoElement, ParentElement, Styled, Window, div, px};
use gpui_material::{MenuItem, Text, Tooltip};
use gpui_material_symbols::Symbol;
use verve_core::kernel::ProxyMode;
use verve_ui_kit::{
    EditorialSplitButton, HeroTogglePill, HeroToggleTone, ModeButtonGroup, ModeOption, MorphLoader,
};

use crate::shell::nav::{symbol_icon, symbol_icon_state};

use super::{OverviewSnapshot, OverviewView};
use crate::bridge::terminal_proxy::{
    LOOPBACK_PROXY_HOST, TerminalShell, format_terminal_proxy_command, resolve_terminal_proxy_host,
};

const COMPACT_TERMINAL_LABEL_BREAKPOINT_PX: f32 = 820.0;

fn format_tun_stack_badge(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mips" => rust_i18n::t!("settings.tun.stack.mips").into_owned(),
        "system" => rust_i18n::t!("settings.tun.stack.system").into_owned(),
        "gvisor" => rust_i18n::t!("settings.tun.stack.gvisor").into_owned(),
        "mixed" => rust_i18n::t!("settings.tun.stack.mixed").into_owned(),
        _ => rust_i18n::t!("settings.tun.stack.mips").into_owned(),
    }
}

impl OverviewView {
    pub(super) fn render_takeover_controls(
        &self,
        snapshot: &OverviewSnapshot<'_>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let runtime = snapshot.runtime;
        let settings = snapshot.settings;

        let sysproxy_requires_kernel = !runtime.kernel_running && !runtime.system_proxy_enabled;
        let sysproxy_disabled = self.sysproxy_toggling || sysproxy_requires_kernel;
        let sysproxy_label = rust_i18n::t!("overview.system_proxy.title").into_owned();
        let sysproxy_status = if self.sysproxy_toggling {
            rust_i18n::t!("overview.toggle_switching").into_owned()
        } else if runtime.system_proxy_enabled && runtime.sysproxy_guard_paused {
            rust_i18n::t!("activity.paused_badge").into_owned()
        } else if runtime.system_proxy_enabled {
            rust_i18n::t!("settings.external_controller.status_enabled").into_owned()
        } else if sysproxy_requires_kernel {
            rust_i18n::t!("shell.health.stopped").into_owned()
        } else {
            rust_i18n::t!("settings.external_controller.status_disabled").into_owned()
        };

        let sysproxy_icon = if self.sysproxy_toggling {
            MorphLoader::new("overview-sysproxy-loader", sysproxy_label.clone())
                .size(px(20.0))
                .into_any_element()
        } else {
            symbol_icon_state(Symbol::SHIELD, runtime.system_proxy_enabled)
                .size(px(22.0))
                .into_any_element()
        };

        let sysproxy_view = cx.weak_entity();
        let sysproxy_switch = HeroTogglePill::new(
            "overview-system-proxy",
            sysproxy_label,
            runtime.system_proxy_enabled,
        )
        .tone(HeroToggleTone::Primary)
        .icon(sysproxy_icon)
        .status_label(sysproxy_status)
        .disabled(sysproxy_disabled)
        .on_change(move |enabled, window, cx| {
            let _ = sysproxy_view.update(cx, |this, cx| {
                this.set_system_proxy(enabled, window, cx);
            });
        });

        let sysproxy_tooltip = if sysproxy_requires_kernel {
            Some(rust_i18n::t!("overview.system_proxy.requires_kernel").into_owned())
        } else if runtime.sysproxy_guard_paused {
            Some(rust_i18n::t!("overview.system_proxy.guard_paused").into_owned())
        } else {
            None
        };

        let sysproxy_slot = div()
            .flex_1()
            .min_w(px(210.0))
            .child(match sysproxy_tooltip {
                Some(tip) => Tooltip::plain("overview-sysproxy-tooltip", sysproxy_switch, tip)
                    .into_any_element(),
                None => sysproxy_switch.into_any_element(),
            });

        let tun_requires_kernel = !runtime.kernel_running && !runtime.tun_enabled;
        let tun_busy = self.tun_toggling || runtime.tun_verifying;
        let tun_disabled = tun_busy || tun_requires_kernel;
        let tun_label = rust_i18n::t!("overview.tun.title").into_owned();
        let tun_status = if tun_busy {
            rust_i18n::t!("overview.toggle_switching").into_owned()
        } else if runtime.tun_enabled {
            format_tun_stack_badge(&settings.syncable.tun.stack)
        } else if runtime.service_needs_repair {
            rust_i18n::t!("overview.status_bar.service_needs_repair").into_owned()
        } else if tun_requires_kernel {
            rust_i18n::t!("shell.health.stopped").into_owned()
        } else {
            rust_i18n::t!("settings.external_controller.status_disabled").into_owned()
        };

        let tun_icon = if tun_busy {
            MorphLoader::new("overview-tun-loader", tun_label.clone())
                .size(px(20.0))
                .into_any_element()
        } else {
            symbol_icon_state(Symbol::ROUTER, runtime.tun_enabled)
                .size(px(22.0))
                .into_any_element()
        };

        let tun_view = cx.weak_entity();
        let tun_switch = HeroTogglePill::new("overview-tun-mode", tun_label, runtime.tun_enabled)
            .tone(HeroToggleTone::Primary)
            .icon(tun_icon)
            .status_label(tun_status)
            .disabled(tun_disabled)
            .on_change(move |enabled, window, cx| {
                let _ = tun_view.update(cx, |this, cx| {
                    this.set_tun_enabled(enabled, window, cx);
                });
            });

        let tun_tooltip = if runtime.service_needs_repair {
            Some(rust_i18n::t!("shell.runtime_alert.service_repair_title").into_owned())
        } else if tun_requires_kernel {
            Some(rust_i18n::t!("overview.tun.requires_kernel").into_owned())
        } else {
            None
        };

        let tun_slot = div().flex_1().min_w(px(210.0)).child(match tun_tooltip {
            Some(tip) => Tooltip::plain("overview-tun-tooltip", tun_switch, tip).into_any_element(),
            None => tun_switch.into_any_element(),
        });

        div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(14.0))
            .child(sysproxy_slot)
            .child(tun_slot)
    }

    pub(super) fn render_controls_strip(
        &self,
        snapshot: &OverviewSnapshot<'_>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let runtime = snapshot.runtime;
        let selected_mode = match runtime.proxy_mode {
            ProxyMode::Rule => "rule",
            ProxyMode::Global => "global",
            ProxyMode::Direct => "direct",
        };
        let mode_commands = self.commands.clone();
        let mode_group = ModeButtonGroup::new(
            "overview-proxy-mode",
            rust_i18n::t!("common.proxy_mode_label").into_owned(),
            [
                ModeOption::new("rule", rust_i18n::t!("mode.rule").into_owned()),
                ModeOption::new("global", rust_i18n::t!("mode.global").into_owned()),
                ModeOption::new("direct", rust_i18n::t!("mode.direct").into_owned()),
            ],
        )
        .selected(selected_mode)
        .on_change(move |selected, _, _| {
            let mode = match selected.as_ref() {
                "global" => ProxyMode::Global,
                "direct" => ProxyMode::Direct,
                _ => ProxyMode::Rule,
            };
            mode_commands.set_proxy_mode(mode);
        });

        let terminal_split = self.render_terminal_proxy_split(snapshot, window, cx);

        div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(mode_group)
            .child(terminal_split)
    }

    fn render_terminal_proxy_split(
        &self,
        snapshot: &OverviewSnapshot<'_>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let runtime = snapshot.runtime;
        let settings = snapshot.settings;
        let tokens = snapshot.tokens;
        let compact =
            f32::from(window.viewport_size().width) < COMPACT_TERMINAL_LABEL_BREAKPOINT_PX;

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
                .radio(active_shell == shell)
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

        EditorialSplitButton::new(
            "overview-terminal-proxy-split",
            copy_label,
            rust_i18n::t!("overview.terminal_proxy.select_shell").into_owned(),
            shell_menu_items,
        )
        .menu_anchor(Anchor::TopRight)
        .tooltip(terminal_cmd)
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
        })
    }
}
