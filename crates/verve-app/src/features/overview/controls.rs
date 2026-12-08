//! Overview sculptural takeover controls (`HeroTogglePill` for System Proxy & TUN Mode)
//! and centered Material 3 Expressive connected `ModeButtonGroup` (`Rule` / `Global` / `Direct`).

use gpui::{Context, IntoElement, ParentElement, Styled, div, px};
use gpui_material::Tooltip;
use gpui_material_symbols::Symbol;
use verve_core::RuntimeSlice;
use verve_core::kernel::ProxyMode;
use verve_ui_kit::{HeroTogglePill, HeroToggleTone, ModeButtonGroup, ModeOption, MorphLoader};

use crate::shell::nav::symbol_icon_state;

use super::{OverviewSnapshot, OverviewView};

fn format_tun_stack_badge(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "system" => rust_i18n::t!("settings.tun.stack.system").into_owned(),
        "gvisor" => rust_i18n::t!("settings.tun.stack.gvisor").into_owned(),
        _ => rust_i18n::t!("settings.tun.stack.mixed").into_owned(),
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

        let tun_disabled = self.tun_toggling;
        let tun_label = rust_i18n::t!("overview.tun.title").into_owned();
        let tun_status = if self.tun_toggling {
            rust_i18n::t!("overview.toggle_switching").into_owned()
        } else if runtime.tun_enabled {
            format_tun_stack_badge(&settings.syncable.tun.stack)
        } else if runtime.service_needs_repair {
            rust_i18n::t!("overview.status_bar.service_needs_repair").into_owned()
        } else {
            rust_i18n::t!("settings.external_controller.status_disabled").into_owned()
        };

        let tun_icon = if self.tun_toggling {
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

        let tun_slot = div()
            .flex_1()
            .min_w(px(210.0))
            .child(if runtime.service_needs_repair {
                Tooltip::plain(
                    "overview-tun-tooltip",
                    tun_switch,
                    rust_i18n::t!("shell.runtime_alert.service_repair_title").into_owned(),
                )
                .into_any_element()
            } else {
                tun_switch.into_any_element()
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

    pub(super) fn render_mode_switcher(&self, runtime: &RuntimeSlice) -> impl IntoElement + use<> {
        let selected_mode = match runtime.proxy_mode {
            ProxyMode::Rule => "rule",
            ProxyMode::Global => "global",
            ProxyMode::Direct => "direct",
        };
        let mode_commands = self.commands.clone();
        div().w_full().flex().justify_center().child(
            ModeButtonGroup::new(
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
            }),
        )
    }
}
