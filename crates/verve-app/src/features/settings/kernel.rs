//! Kernel & Overrides settings category: log level, unified delay, auto-close connections
//! on proxy switch, delay probe URL/timeout, dual-mode DNS override (curated form + raw YAML
//! `verve-editor` SideSheet), GeoData update, active runtime preview, and kernel restart.

use gpui::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use gpui_material::{
    Banner, Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, SemanticTone, SwitchTile,
    TextField, TextFieldVariant,
};
use gpui_material_symbols::Symbol;
use verve_ui_kit::{SectionCard, theme_tokens};

use super::SettingsView;
use crate::shell::nav::symbol_icon;

impl SettingsView {
    pub(super) fn render_kernel_category(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("settings-category-kernel")
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(self.render_kernel_behavior_card(cx))
            .child(self.render_dns_override_card(cx))
            .child(self.render_geodata_runtime_card(cx))
            .child(self.render_external_controller_card(cx))
    }

    fn render_kernel_behavior_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let syncable = self.store.read(cx).settings().syncable.clone();
        let inputs = self
            .inputs
            .as_ref()
            .expect("settings inputs must be initialized before render");

        let current_level = match syncable.log_level.as_str() {
            "debug" | "warning" | "error" => syncable.log_level.as_str(),
            _ => "info",
        };
        let level_cmd = self.commands.clone();
        let level_syncable = syncable.clone();
        let log_level_selector = ButtonGroup::connected(
            "settings-kernel-log-level",
            rust_i18n::t!("settings.kernel.log_level_label").into_owned(),
            [
                ButtonGroupItem::new(
                    "debug",
                    rust_i18n::t!("settings.kernel.log_level.debug").into_owned(),
                ),
                ButtonGroupItem::new(
                    "info",
                    rust_i18n::t!("settings.kernel.log_level.info").into_owned(),
                ),
                ButtonGroupItem::new(
                    "warning",
                    rust_i18n::t!("settings.kernel.log_level.warning").into_owned(),
                ),
                ButtonGroupItem::new(
                    "error",
                    rust_i18n::t!("settings.kernel.log_level.error").into_owned(),
                ),
            ],
        )
        .selection(ButtonGroupSelection::SingleRequired, [current_level.into()])
        .on_change(move |selected, _, _| {
            if let Some(first) = selected.first() {
                level_cmd.update_kernel_settings(
                    first.as_ref(),
                    level_syncable.unified_delay,
                    level_syncable.auto_close_connections,
                    level_syncable.default_delay_test_url.clone(),
                    level_syncable.default_delay_test_timeout_ms,
                );
            }
        });

        let ud_cmd = self.commands.clone();
        let ud_syncable = syncable.clone();
        let unified_delay_switch = SwitchTile::new(
            "settings-unified-delay",
            rust_i18n::t!("settings.kernel.unified_delay").into_owned(),
            syncable.unified_delay,
        )
        .on_change(move |enabled, _, _| {
            ud_cmd.update_kernel_settings(
                ud_syncable.log_level.clone(),
                enabled,
                ud_syncable.auto_close_connections,
                ud_syncable.default_delay_test_url.clone(),
                ud_syncable.default_delay_test_timeout_ms,
            );
        });

        let ac_cmd = self.commands.clone();
        let ac_syncable = syncable;
        let auto_close_switch = SwitchTile::new(
            "settings-auto-close-connections",
            rust_i18n::t!("settings.kernel.auto_close_connections").into_owned(),
            ac_syncable.auto_close_connections,
        )
        .on_change(move |enabled, _, _| {
            ac_cmd.update_kernel_settings(
                ac_syncable.log_level.clone(),
                ac_syncable.unified_delay,
                enabled,
                ac_syncable.default_delay_test_url.clone(),
                ac_syncable.default_delay_test_timeout_ms,
            );
        });

        let mut delay_url_field = TextField::outlined(
            "settings-delay-test-url",
            rust_i18n::t!("settings.kernel.delay_url_label").into_owned(),
            &inputs.delay_test_url,
        );
        if let Some(err) = self.delay_url_error.as_ref() {
            delay_url_field = delay_url_field.error(err.clone());
        }

        let mut delay_timeout_field = TextField::outlined(
            "settings-delay-test-timeout",
            rust_i18n::t!("settings.kernel.delay_timeout_label").into_owned(),
            &inputs.delay_test_timeout_ms,
        );
        if let Some(err) = self.delay_timeout_error.as_ref() {
            delay_timeout_field = delay_timeout_field.error(err.clone());
        }

        let apply_view = cx.weak_entity();
        let apply_btn = Button::filled(
            "settings-kernel-apply",
            rust_i18n::t!("settings.kernel.apply").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::CHECK))
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_kernel_form(window, cx);
            });
        });

        SectionCard::new()
            .title(rust_i18n::t!("settings.kernel.title").into_owned())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_surface_variant)
                            .child(rust_i18n::t!("settings.kernel.log_level_label").into_owned()),
                    )
                    .child(log_level_selector),
            )
            .child(unified_delay_switch)
            .child(auto_close_switch)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(12.0))
                    .child(div().flex_1().min_w(px(280.0)).child(delay_url_field))
                    .child(div().w(px(200.0)).max_w_full().child(delay_timeout_field)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(apply_btn),
            )
    }

    fn render_dns_override_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let dns = self.store.read(cx).settings().syncable.dns.clone();
        let inputs = self
            .inputs
            .as_ref()
            .expect("settings inputs must be initialized before render");

        let enable_cmd = self.commands.clone();
        let enable_dns = dns.clone();
        let enable_switch = SwitchTile::new(
            "settings-dns-enabled",
            rust_i18n::t!("settings.dns.enabled").into_owned(),
            dns.enabled,
        )
        .on_change(move |enabled, _, _| {
            let mut next = enable_dns.clone();
            next.enabled = enabled;
            enable_cmd.update_dns_settings(next);
        });

        let current_mode = if dns.mode.eq_ignore_ascii_case("yaml") {
            "yaml"
        } else {
            "form"
        };
        let mode_cmd = self.commands.clone();
        let mode_dns = dns.clone();
        let mode_selector = ButtonGroup::connected(
            "settings-dns-mode",
            rust_i18n::t!("settings.dns.mode_label").into_owned(),
            [
                ButtonGroupItem::new("form", rust_i18n::t!("settings.dns.mode.form").into_owned()),
                ButtonGroupItem::new("yaml", rust_i18n::t!("settings.dns.mode.yaml").into_owned()),
            ],
        )
        .selection(ButtonGroupSelection::SingleRequired, [current_mode.into()])
        .on_change(move |selected, _, _| {
            if let Some(first) = selected.first() {
                let mut next = mode_dns.clone();
                next.mode = first.as_ref().to_owned();
                mode_cmd.update_dns_settings(next);
            }
        });

        let edit_yaml_view = cx.weak_entity();
        let edit_yaml_btn = Button::tonal(
            "settings-dns-open-yaml-editor",
            rust_i18n::t!("settings.dns.edit_yaml_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::CODE))
        .on_activate(move |window, cx| {
            let _ = edit_yaml_view.update(cx, |this, cx| {
                this.open_dns_yaml_sheet(window, cx);
            });
        });

        let mut card = SectionCard::new()
            .title(rust_i18n::t!("settings.dns.title").into_owned())
            .child(enable_switch)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_end()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(tokens.on_surface_variant)
                                    .child(rust_i18n::t!("settings.dns.mode_label").into_owned()),
                            )
                            .child(mode_selector),
                    )
                    .child(edit_yaml_btn),
            );

        if current_mode == "form" {
            let current_enhanced = if dns.enhanced_mode.eq_ignore_ascii_case("redir-host") {
                "redir-host"
            } else {
                "fake-ip"
            };
            let enh_cmd = self.commands.clone();
            let enh_dns = dns.clone();
            let enhanced_selector = ButtonGroup::connected(
                "settings-dns-enhanced-mode",
                rust_i18n::t!("settings.dns.enhanced_mode_label").into_owned(),
                [
                    ButtonGroupItem::new(
                        "fake-ip",
                        rust_i18n::t!("settings.dns.enhanced.fake_ip").into_owned(),
                    ),
                    ButtonGroupItem::new(
                        "redir-host",
                        rust_i18n::t!("settings.dns.enhanced.redir_host").into_owned(),
                    ),
                ],
            )
            .selection(
                ButtonGroupSelection::SingleRequired,
                [current_enhanced.into()],
            )
            .on_change(move |selected, _, _| {
                if let Some(first) = selected.first() {
                    let mut next = enh_dns.clone();
                    next.enhanced_mode = first.as_ref().to_owned();
                    enh_cmd.update_dns_settings(next);
                }
            });

            let fake_ip_range_field = TextField::outlined(
                "settings-dns-fake-ip-range",
                rust_i18n::t!("settings.dns.fake_ip_range_label").into_owned(),
                &inputs.dns_fake_ip_range,
            );
            let fake_ip_filter_field = TextField::outlined(
                "settings-dns-fake-ip-filter",
                rust_i18n::t!("settings.dns.fake_ip_filter_label").into_owned(),
                &inputs.dns_fake_ip_filter,
            );
            let default_ns_field = TextField::outlined(
                "settings-dns-default-ns",
                rust_i18n::t!("settings.dns.default_ns_label").into_owned(),
                &inputs.dns_default_nameserver,
            );
            let nameserver_field = TextField::outlined(
                "settings-dns-nameserver",
                rust_i18n::t!("settings.dns.nameserver_label").into_owned(),
                &inputs.dns_nameserver,
            );
            let direct_ns_field = TextField::outlined(
                "settings-dns-direct-ns",
                rust_i18n::t!("settings.dns.direct_ns_label").into_owned(),
                &inputs.dns_direct_nameserver,
            );
            let fallback_field = TextField::outlined(
                "settings-dns-fallback",
                rust_i18n::t!("settings.dns.fallback_label").into_owned(),
                &inputs.dns_fallback,
            );
            let hosts_field = TextField::multiline(
                "settings-dns-hosts",
                rust_i18n::t!("settings.dns.hosts_label").into_owned(),
                &inputs.dns_hosts,
            )
            .variant(TextFieldVariant::Outlined);

            let apply_view = cx.weak_entity();
            let apply_btn = Button::filled(
                "settings-dns-apply",
                rust_i18n::t!("settings.dns.apply").into_owned(),
            )
            .leading_icon(symbol_icon(Symbol::CHECK))
            .on_activate(move |window, cx| {
                let _ = apply_view.update(cx, |this, cx| {
                    this.apply_dns_form(window, cx);
                });
            });

            let defaults_view = cx.weak_entity();
            let defaults_btn = Button::outlined(
                "settings-dns-safe-defaults",
                rust_i18n::t!("settings.dns.safe_defaults").into_owned(),
            )
            .leading_icon(symbol_icon(Symbol::RESTART_ALT))
            .on_activate(move |window, cx| {
                let _ = defaults_view.update(cx, |this, cx| {
                    this.apply_dns_safe_defaults(window, cx);
                });
            });

            card = card
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(tokens.on_surface_variant)
                                .child(
                                    rust_i18n::t!("settings.dns.enhanced_mode_label").into_owned(),
                                ),
                        )
                        .child(enhanced_selector),
                )
                .when(current_enhanced == "fake-ip", |card| {
                    card.child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(12.0))
                            .child(div().w(px(220.0)).max_w_full().child(fake_ip_range_field))
                            .child(div().flex_1().min_w(px(240.0)).child(fake_ip_filter_field)),
                    )
                })
                .child(default_ns_field)
                .child(nameserver_field)
                .child(direct_ns_field)
                .child(fallback_field)
                .child(hosts_field)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(10.0))
                        .child(apply_btn)
                        .child(defaults_btn),
                );
        }

        card
    }

    fn render_geodata_runtime_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let kernel_running = self.store.read(cx).runtime().kernel_running;

        let geo_view = cx.weak_entity();
        let geodata_btn = Button::tonal(
            "settings-update-geodata",
            rust_i18n::t!("settings.kernel.update_geodata").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::CLOUD_DOWNLOAD))
        .loading(self.geodata_updating)
        .disabled(!kernel_running)
        .on_activate(move |window, cx| {
            let _ = geo_view.update(cx, |this, cx| {
                this.trigger_update_geodata(window, cx);
            });
        });

        let preview_view = cx.weak_entity();
        let preview_btn = Button::outlined(
            "settings-preview-active-yaml",
            rust_i18n::t!("settings.kernel.preview_active_yaml").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::DESCRIPTION))
        .on_activate(move |window, cx| {
            let _ = preview_view.update(cx, |this, cx| {
                this.open_active_yaml_preview(window, cx);
            });
        });

        let restart_cmd = self.commands.clone();
        let restart_btn = Button::outlined(
            "settings-kernel-restart",
            rust_i18n::t!("settings.kernel.restart_kernel").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .on_activate(move |_, _| {
            restart_cmd.restart_kernel();
            restart_cmd
                .notify_info(rust_i18n::t!("settings.kernel.kernel_restarting_toast").into_owned());
        });

        SectionCard::new()
            .title(rust_i18n::t!("settings.kernel.runtime_title").into_owned())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.0))
                    .child(geodata_btn)
                    .child(preview_btn)
                    .child(restart_btn),
            )
    }

    fn render_external_controller_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let saved_enabled = self
            .store
            .read(cx)
            .settings()
            .syncable
            .external_controller
            .enabled;
        let expanded = self.external_controller_expanded;
        let chevron = if expanded {
            Symbol::EXPAND_MORE
        } else {
            Symbol::CHEVRON_RIGHT
        };

        let status_label = if saved_enabled {
            rust_i18n::t!("settings.external_controller.status_enabled").into_owned()
        } else {
            rust_i18n::t!("settings.external_controller.status_disabled").into_owned()
        };
        let (badge_bg, badge_fg) = if saved_enabled {
            (tokens.primary_container, tokens.on_primary_container)
        } else {
            (tokens.surface_container_high, tokens.on_surface_variant)
        };

        let toggle_view = cx.weak_entity();
        let header = div()
            .id("settings-ext-ctrl-header")
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                let _ = toggle_view.update(cx, |this, cx| {
                    this.toggle_external_controller_expanded(cx);
                });
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_color(tokens.on_surface_variant)
                            .child(symbol_icon(chevron).size(px(20.0))),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tokens.on_surface)
                            .child(
                                rust_i18n::t!("settings.external_controller.title").into_owned(),
                            ),
                    ),
            )
            .child(
                div()
                    .px(px(10.0))
                    .py(px(3.0))
                    .rounded_full()
                    .bg(badge_bg)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(badge_fg)
                    .child(status_label),
            );

        let mut card = div()
            .id("settings-ext-ctrl-card")
            .w_full()
            .p(px(16.0))
            .rounded(px(16.0))
            .bg(tokens.surface_container_low)
            .border_1()
            .border_color(tokens.outline_variant)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(header);

        if !expanded {
            return card;
        }

        let inputs = self
            .inputs
            .as_ref()
            .expect("settings inputs must be initialized before render");

        let enable_view = cx.weak_entity();
        let enable_switch = SwitchTile::new(
            "settings-ext-ctrl-enabled",
            rust_i18n::t!("settings.external_controller.enabled").into_owned(),
            self.ext_ctrl_enabled_draft,
        )
        .on_change(move |enabled, _, cx| {
            let _ = enable_view.update(cx, |this, cx| {
                this.set_external_controller_enabled_draft(enabled, cx);
            });
        });

        let listen_addr_field = TextField::outlined(
            "settings-ext-ctrl-listen-addr",
            rust_i18n::t!("settings.external_controller.listen_addr_label").into_owned(),
            &inputs.ext_ctrl_listen_addr,
        );

        let secret_field = TextField::secure(
            "settings-ext-ctrl-secret",
            rust_i18n::t!("settings.external_controller.secret_label").into_owned(),
            &inputs.ext_ctrl_secret,
        )
        .variant(TextFieldVariant::Outlined);

        let gen_view = cx.weak_entity();
        let gen_secret_btn = Button::outlined(
            "settings-ext-ctrl-generate-secret",
            rust_i18n::t!("settings.external_controller.generate_secret_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::KEY))
        .on_activate(move |window, cx| {
            let _ = gen_view.update(cx, |this, cx| {
                this.generate_external_controller_secret(window, cx);
            });
        });

        let cors_origins_field = TextField::outlined(
            "settings-ext-ctrl-cors-origins",
            rust_i18n::t!("settings.external_controller.cors_origins_label").into_owned(),
            &inputs.ext_ctrl_cors_origins,
        );

        let private_view = cx.weak_entity();
        let cors_private_switch = SwitchTile::new(
            "settings-ext-ctrl-cors-private",
            rust_i18n::t!("settings.external_controller.cors_private_network").into_owned(),
            self.ext_ctrl_cors_private_draft,
        )
        .on_change(move |enabled, _, cx| {
            let _ = private_view.update(cx, |this, cx| {
                this.set_external_controller_cors_private_draft(enabled, cx);
            });
        });

        let apply_view = cx.weak_entity();
        let apply_btn = Button::filled(
            "settings-ext-ctrl-apply",
            rust_i18n::t!("settings.external_controller.apply").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::CHECK))
        .loading(self.ext_ctrl_saving)
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_external_controller_form(window, cx);
            });
        });

        card = card
            .child(
                Banner::new(
                    "settings-ext-ctrl-warning",
                    rust_i18n::t!("settings.external_controller.warning").into_owned(),
                )
                .icon(symbol_icon(Symbol::SHIELD)),
            )
            .child(enable_switch)
            .child(div().w(px(280.0)).max_w_full().child(listen_addr_field))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_start()
                    .gap(px(10.0))
                    .child(div().flex_1().min_w(px(260.0)).child(secret_field))
                    .child(div().pt(px(6.0)).child(gen_secret_btn)),
            )
            .child(cors_origins_field)
            .child(cors_private_switch);

        if let Some(err) = self.ext_ctrl_error.as_ref() {
            card = card.child(
                Banner::new("settings-ext-ctrl-error", err.clone())
                    .tone(SemanticTone::Danger)
                    .icon(symbol_icon(Symbol::ERROR)),
            );
        }

        card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(apply_btn),
        )
    }
}
