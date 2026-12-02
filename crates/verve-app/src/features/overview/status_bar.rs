//! Overview compact bottom runtime status bar: kernel version, port, uptime, service status,
//! and on-demand exit IP lookup.

use gpui::{Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Styled, div, px};
use gpui_material::{ControlSize, IconButton};
use gpui_material_symbols::Symbol;
use verve_core::{RuntimeSlice, ServiceStatus, SettingsSlice};
use verve_ui_kit::theme_tokens;

use crate::shell::nav::symbol_icon;

use super::{OverviewView, format_exit_ip_summary, format_kernel_uptime};

impl OverviewView {
    pub(super) fn render_status_bar(
        &self,
        runtime: &RuntimeSlice,
        settings: &SettingsSlice,
        now_unix_secs: i64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let kernel_version = runtime
            .kernel_version
            .as_deref()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or("--")
            .to_owned();
        let mixed_port = format!(":{}", runtime.mixed_port);
        let uptime = format_kernel_uptime(
            runtime.kernel_running,
            runtime.kernel_started_at_unix_secs,
            now_unix_secs,
        );

        let (service_label, service_dot_color) = if runtime.service_needs_repair {
            (
                rust_i18n::t!("overview.status_bar.service_needs_repair").into_owned(),
                tokens.error,
            )
        } else if settings.local.service_mode_enabled {
            match &runtime.service_status {
                ServiceStatus::Available { .. } => (
                    rust_i18n::t!("overview.status_bar.service_active").into_owned(),
                    tokens.success,
                ),
                ServiceStatus::Unavailable { .. } => (
                    rust_i18n::t!("overview.status_bar.service_unavailable").into_owned(),
                    tokens.error,
                ),
                ServiceStatus::Unknown => (
                    rust_i18n::t!("overview.status_bar.service_probing").into_owned(),
                    tokens.warning,
                ),
            }
        } else {
            match &runtime.service_status {
                ServiceStatus::Available { .. } => (
                    rust_i18n::t!("overview.status_bar.service_direct_ready").into_owned(),
                    tokens.primary,
                ),
                ServiceStatus::Unavailable { .. } | ServiceStatus::Unknown => (
                    rust_i18n::t!("overview.status_bar.service_direct").into_owned(),
                    tokens.outline,
                ),
            }
        };

        let status_item = |label: String, value: String| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(tokens.on_surface_variant)
                        .child(label),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.on_surface)
                        .child(value),
                )
        };

        div()
            .id("overview-status-bar")
            .w_full()
            .px(px(14.0))
            .py(px(8.0))
            .rounded(px(12.0))
            .bg(tokens.surface_container_low)
            .border_1()
            .border_color(tokens.outline_variant)
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(status_item(
                rust_i18n::t!("overview.status_bar.kernel").into_owned(),
                kernel_version,
            ))
            .child(status_item(
                rust_i18n::t!("common.mixed_port").into_owned(),
                mixed_port,
            ))
            .child(status_item(
                rust_i18n::t!("overview.status_bar.uptime").into_owned(),
                uptime,
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child(rust_i18n::t!("overview.status_bar.service").into_owned()),
                    )
                    .child(div().size(px(8.0)).rounded_full().bg(service_dot_color))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_surface)
                            .child(service_label),
                    ),
            )
            .child({
                let exit_view = cx.weak_entity();
                let mut exit_row = div()
                    .id("overview-exit-ip-section")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child(rust_i18n::t!("overview.status_bar.exit_ip").into_owned()),
                    );

                if self.exit_ip_loading {
                    exit_row = exit_row.child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_surface_variant)
                            .child(
                                rust_i18n::t!("overview.status_bar.exit_ip_checking").into_owned(),
                            ),
                    );
                } else if self.exit_ip_error.is_some() {
                    exit_row = exit_row.child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.error)
                            .child(
                                rust_i18n::t!("overview.status_bar.exit_ip_failed").into_owned(),
                            ),
                    );
                } else if let Some(info) = &self.exit_ip {
                    let route_badge_bg = if info.via_proxy {
                        tokens.primary_container
                    } else {
                        tokens.surface_container_high
                    };
                    let route_badge_fg = if info.via_proxy {
                        tokens.on_primary_container
                    } else {
                        tokens.on_surface_variant
                    };
                    let route_badge_text = if info.via_proxy {
                        rust_i18n::t!("overview.status_bar.exit_ip_proxy").into_owned()
                    } else {
                        rust_i18n::t!("overview.status_bar.exit_ip_direct").into_owned()
                    };
                    exit_row = exit_row
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(tokens.on_surface)
                                .child(format_exit_ip_summary(info)),
                        )
                        .child(
                            div()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded_full()
                                .bg(route_badge_bg)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(route_badge_fg)
                                .child(route_badge_text),
                        );
                } else {
                    exit_row = exit_row.child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_surface_variant)
                            .child("--"),
                    );
                }

                exit_row.child(
                    IconButton::new(
                        "overview-exit-ip-refresh",
                        rust_i18n::t!("overview.status_bar.exit_ip_refresh").into_owned(),
                        symbol_icon(Symbol::REFRESH),
                    )
                    .size(ControlSize::ExtraSmall)
                    .disabled(self.exit_ip_loading)
                    .on_activate(move |window, cx| {
                        let _ = exit_view.update(cx, |this, cx| {
                            this.refresh_exit_ip(window, cx);
                        });
                    }),
                )
            })
    }
}
