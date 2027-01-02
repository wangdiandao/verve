use crate::features::settings::validators::{
    format_list_entries, normalize_optional_text, normalize_tun_stack, parse_list_entries,
    validate_tun_mtu,
};
use crate::features::settings::{
    Field, SettingsView, editorial_list_section, editorial_number_input, editorial_text_field,
    setting_content_item, setting_control_item, setting_switch_tile, tonal_banner,
    validation_error_pill,
};
use crate::shell::nav::symbol_icon;
use gpui::{Context, IntoElement, ParentElement, SharedString, Styled, Window, div, px};
use gpui_material::{Button, ControlSize, ListSection, SemanticTone};
use gpui_material_symbols::Symbol;
use verve_core::SettingsSlice;
use verve_core::config::TunConfig;
use verve_ui_kit::{ModeButtonGroup, ModeOption, theme_tokens};

impl SettingsView {
    /// Returns the inline validation error for TUN MTU, if any.
    pub fn tun_mtu_error(&self) -> Option<&str> {
        self.network.tun_mtu_error.as_deref()
    }

    /// Returns the backend error from the most recent TUN form save attempt, if any.
    #[must_use]
    pub fn tun_apply_error(&self) -> Option<&str> {
        self.network.tun_apply_error.as_deref()
    }

    /// Returns `true` while a TUN settings update is in flight.
    #[must_use]
    pub const fn is_tun_saving(&self) -> bool {
        self.network.tun_saving
    }

    /// Updates the TUN MTU draft input programmatically.
    pub fn set_tun_mtu_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let field = self
            .network
            .ensure_inputs(&settings, window, cx)
            .tun_mtu
            .clone();
        let value = value.into();
        field.update(cx, |state, cx| state.set_text(value, window, cx));
        self.network.dirty.tun_mtu = true;
        self.network.tun_mtu_error = None;
        cx.notify();
    }

    /// Updates the TUN DNS hijack draft input programmatically.
    pub fn set_tun_dns_hijack_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let field = self
            .network
            .ensure_inputs(&settings, window, cx)
            .tun_dns_hijack
            .clone();
        let value = value.into();
        field.update(cx, |state, cx| state.set_value(value, window, cx));
        self.network.dirty.tun_dns_hijack = true;
        cx.notify();
    }

    /// Updates the TUN exclude routes draft input programmatically.
    pub fn set_tun_exclude_routes_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let field = self
            .network
            .ensure_inputs(&settings, window, cx)
            .tun_exclude_routes
            .clone();
        let value = value.into();
        field.update(cx, |state, cx| state.set_value(value, window, cx));
        self.network.dirty.tun_exclude_routes = true;
        cx.notify();
    }

    /// Updates the local TUN interface name draft input programmatically.
    pub fn set_tun_interface_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let field = self
            .network
            .ensure_inputs(&settings, window, cx)
            .tun_interface
            .clone();
        let value = value.into();
        field.update(cx, |state, cx| state.set_value(value, window, cx));
        self.network.dirty.tun_interface = true;
        cx.notify();
    }

    /// Validates TUN form fields and dispatches [`crate::bridge::CommandDispatcher::request_update_tun_settings`].
    pub fn apply_tun_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.network.tun_saving {
            return false;
        }
        let settings = self.store.read(cx).settings().clone();
        let (mtu_ent, hijack_ent, exclude_ent, exclude_if_ent, include_if_ent, iface_ent) = {
            let inputs = self.network.ensure_inputs(&settings, window, cx);
            (
                inputs.tun_mtu.clone(),
                inputs.tun_dns_hijack.clone(),
                inputs.tun_exclude_routes.clone(),
                inputs.tun_exclude_interface.clone(),
                inputs.tun_include_interface.clone(),
                inputs.tun_interface.clone(),
            )
        };

        let mtu_raw = mtu_ent.read(cx).text(cx);
        let Some(mtu) = validate_tun_mtu(mtu_raw.as_ref()) else {
            self.network.tun_mtu_error =
                Some(rust_i18n::t!("settings.tun.mtu_invalid").into_owned());
            cx.notify();
            return false;
        };

        let dns_hijack = parse_list_entries(hijack_ent.read(cx).value().as_ref());
        let route_exclude_address = parse_list_entries(exclude_ent.read(cx).value().as_ref());
        let exclude_interface = parse_list_entries(exclude_if_ent.read(cx).value().as_ref());
        let include_interface = parse_list_entries(include_if_ent.read(cx).value().as_ref());
        let tun_interface_name = normalize_optional_text(iface_ent.read(cx).value().as_ref());

        let current_tun = &settings.syncable.tun;
        let stack = normalize_tun_stack(&current_tun.stack)
            .unwrap_or("mixed")
            .to_owned();

        let next_tun = TunConfig {
            stack,
            auto_route: current_tun.auto_route,
            strict_route: current_tun.strict_route,
            dns_hijack: dns_hijack.clone(),
            mtu,
            route_exclude_address: route_exclude_address.clone(),
            exclude_interface: exclude_interface.clone(),
            include_interface: include_interface.clone(),
            auto_detect_interface: current_tun.auto_detect_interface,
        };

        self.network.tun_mtu_error = None;
        self.network.tun_apply_error = None;
        self.network.tun_saving = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        let saved_iface = tun_interface_name.clone();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_update_tun_settings(next_tun, tun_interface_name)
                    .await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.network.tun_saving = false;
                        match res {
                            Ok(()) => {
                                this.network.tun_apply_error = None;
                                this.network.dirty.tun_mtu = false;
                                this.network.dirty.tun_dns_hijack = false;
                                this.network.dirty.tun_exclude_routes = false;
                                this.network.dirty.tun_exclude_interface = false;
                                this.network.dirty.tun_include_interface = false;
                                this.network.dirty.tun_interface = false;
                                mtu_ent.update(cx, |state, cx| {
                                    state.set_value(f64::from(mtu), window, cx)
                                });
                                hijack_ent.update(cx, |state, cx| {
                                    state.set_value(format_list_entries(&dns_hijack), window, cx)
                                });
                                exclude_ent.update(cx, |state, cx| {
                                    state.set_value(
                                        format_list_entries(&route_exclude_address),
                                        window,
                                        cx,
                                    )
                                });
                                exclude_if_ent.update(cx, |state, cx| {
                                    state.set_value(
                                        format_list_entries(&exclude_interface),
                                        window,
                                        cx,
                                    )
                                });
                                include_if_ent.update(cx, |state, cx| {
                                    state.set_value(
                                        format_list_entries(&include_interface),
                                        window,
                                        cx,
                                    )
                                });
                                iface_ent.update(cx, |state, cx| {
                                    state.set_value(saved_iface.unwrap_or_default(), window, cx)
                                });
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.saved_toast").into_owned(),
                                );
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.network.tun_apply_error = Some(msg.clone());
                                this.commands.notify_error(msg);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Populates [`TunConfig::safe_defaults()`], clears interface override, and persists immediately.
    pub fn apply_tun_safe_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.network.tun_saving {
            return;
        }
        let settings = self.store.read(cx).settings().clone();
        let (mtu_ent, hijack_ent, exclude_ent, exclude_if_ent, include_if_ent, iface_ent) = {
            let inputs = self.network.ensure_inputs(&settings, window, cx);
            (
                inputs.tun_mtu.clone(),
                inputs.tun_dns_hijack.clone(),
                inputs.tun_exclude_routes.clone(),
                inputs.tun_exclude_interface.clone(),
                inputs.tun_include_interface.clone(),
                inputs.tun_interface.clone(),
            )
        };
        let defaults = TunConfig::safe_defaults();
        let defaults_for_ui = defaults.clone();

        self.network.tun_mtu_error = None;
        self.network.tun_apply_error = None;
        self.network.tun_saving = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_update_tun_settings(defaults, None).await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.network.tun_saving = false;
                        match res {
                            Ok(()) => {
                                this.network.tun_apply_error = None;
                                this.network.dirty.tun_mtu = false;
                                this.network.dirty.tun_dns_hijack = false;
                                this.network.dirty.tun_exclude_routes = false;
                                this.network.dirty.tun_exclude_interface = false;
                                this.network.dirty.tun_include_interface = false;
                                this.network.dirty.tun_interface = false;
                                mtu_ent.update(cx, |state, cx| {
                                    state.set_value(f64::from(defaults_for_ui.mtu), window, cx)
                                });
                                hijack_ent.update(cx, |state, cx| {
                                    state.set_value(
                                        format_list_entries(&defaults_for_ui.dns_hijack),
                                        window,
                                        cx,
                                    )
                                });
                                exclude_ent.update(cx, |state, cx| {
                                    state.set_value(
                                        format_list_entries(&defaults_for_ui.route_exclude_address),
                                        window,
                                        cx,
                                    )
                                });
                                exclude_if_ent.update(cx, |state, cx| {
                                    state.set_value(
                                        format_list_entries(&defaults_for_ui.exclude_interface),
                                        window,
                                        cx,
                                    )
                                });
                                include_if_ent.update(cx, |state, cx| {
                                    state.set_value(
                                        format_list_entries(&defaults_for_ui.include_interface),
                                        window,
                                        cx,
                                    )
                                });
                                iface_ent.update(cx, |state, cx| state.set_value("", window, cx));
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.saved_toast").into_owned(),
                                );
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.network.tun_apply_error = Some(msg.clone());
                                this.commands.notify_error(msg);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    pub(super) fn render_tun_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let tun = &settings.syncable.tun;
        let local_iface = settings.local.tun_interface_name.clone();
        let Some(inputs) = self.network.inputs.as_ref() else {
            return div().into_any_element();
        };

        let current_stack = normalize_tun_stack(&tun.stack).unwrap_or("mips");
        let stack_commands = self.commands.clone();
        let stack_tun = tun.clone();
        let stack_iface = local_iface.clone();
        let stack_selector = ModeButtonGroup::new(
            "settings-tun-stack",
            rust_i18n::t!("settings.tun.stack_label").into_owned(),
            [
                ModeOption::new(
                    "mips",
                    rust_i18n::t!("settings.tun.stack.mips").into_owned(),
                ),
                ModeOption::new(
                    "mixed",
                    rust_i18n::t!("settings.tun.stack.mixed").into_owned(),
                ),
                ModeOption::new(
                    "system",
                    rust_i18n::t!("settings.tun.stack.system").into_owned(),
                ),
                ModeOption::new(
                    "gvisor",
                    rust_i18n::t!("settings.tun.stack.gvisor").into_owned(),
                ),
            ],
        )
        .size(ControlSize::Small)
        .track_color(Some(tokens.surface_container_high))
        .selected(current_stack)
        .on_change(move |selected, _, _| {
            if let Some(stack) = normalize_tun_stack(selected.as_ref()) {
                let mut next = stack_tun.clone();
                next.stack = stack.to_owned();
                stack_commands.update_tun_settings(next, stack_iface.clone());
            }
        });

        let auto_route_commands = self.commands.clone();
        let auto_route_tun = tun.clone();
        let auto_route_iface = local_iface.clone();
        let auto_route_row = setting_switch_tile(
            "settings-tun-auto-route",
            rust_i18n::t!("settings.tun.auto_route").into_owned(),
            tun.auto_route,
            false,
            &tokens,
            move |enabled, _, _| {
                let mut next = auto_route_tun.clone();
                next.auto_route = enabled;
                auto_route_commands.update_tun_settings(next, auto_route_iface.clone());
            },
        );

        let strict_route_commands = self.commands.clone();
        let strict_route_tun = tun.clone();
        let strict_route_iface = local_iface;
        let strict_route_row = setting_switch_tile(
            "settings-tun-strict-route",
            rust_i18n::t!("settings.tun.strict_route").into_owned(),
            tun.strict_route,
            false,
            &tokens,
            move |enabled, _, _| {
                let mut next = strict_route_tun.clone();
                next.strict_route = enabled;
                strict_route_commands.update_tun_settings(next, strict_route_iface.clone());
            },
        );

        let auto_disable_commands = self.commands.clone();
        let auto_disable_row = setting_switch_tile(
            "settings-tun-auto-disable-sysproxy",
            rust_i18n::t!("settings.tun.auto_disable_sysproxy").into_owned(),
            settings.syncable.auto_disable_sysproxy_on_tun,
            false,
            &tokens,
            move |enabled, _, _| {
                auto_disable_commands.set_auto_disable_sysproxy_on_tun(enabled);
            },
        );

        let mtu_field = editorial_number_input(
            "settings-tun-mtu",
            rust_i18n::t!("settings.tun.mtu_label").into_owned(),
            &inputs.tun_mtu,
            &tokens,
        )
        .placeholder(rust_i18n::t!("settings.tun.mtu_placeholder").into_owned())
        .invalid(self.network.tun_mtu_error.is_some());

        let interface_field = editorial_text_field(
            "settings-tun-interface",
            rust_i18n::t!("settings.tun.interface_label").into_owned(),
            &inputs.tun_interface,
            &tokens,
        );

        let mut mtu_iface_content = div().w_full().flex().flex_col().child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(12.0))
                .child(
                    div()
                        .w(px(200.0))
                        .max_w_full()
                        .child(self.target(Field::Mtu, mtu_field)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.0))
                        .child(self.target(Field::TunInterface, interface_field)),
                ),
        );
        if let Some(err) = self.network.tun_mtu_error.as_ref() {
            mtu_iface_content = mtu_iface_content
                .child(div().pt(px(8.0)).child(validation_error_pill(err.clone())));
        }
        let mtu_iface_row = setting_content_item(
            "settings-tun-mtu-iface-row",
            rust_i18n::t!("settings.tun.mtu_label").into_owned(),
            mtu_iface_content,
            &tokens,
        );

        let dns_hijack_field = editorial_text_field(
            "settings-tun-dns-hijack",
            rust_i18n::t!("settings.tun.dns_hijack_label").into_owned(),
            &inputs.tun_dns_hijack,
            &tokens,
        );
        let exclude_routes_field = editorial_text_field(
            "settings-tun-exclude-routes",
            rust_i18n::t!("settings.tun.exclude_routes_label").into_owned(),
            &inputs.tun_exclude_routes,
            &tokens,
        );
        let routes_row = setting_content_item(
            "settings-tun-routes-row",
            rust_i18n::t!("settings.tun.dns_hijack_label").into_owned(),
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.0))
                        .child(self.target(Field::DnsHijack, dns_hijack_field)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.0))
                        .child(self.target(Field::ExcludeRoutes, exclude_routes_field)),
                ),
            &tokens,
        );

        let exclude_interface_field = editorial_text_field(
            "settings-tun-exclude-interface",
            rust_i18n::t!("settings.tun.exclude_interface_label").into_owned(),
            &inputs.tun_exclude_interface,
            &tokens,
        );
        let include_interface_field = editorial_text_field(
            "settings-tun-include-interface",
            rust_i18n::t!("settings.tun.include_interface_label").into_owned(),
            &inputs.tun_include_interface,
            &tokens,
        );
        let interfaces_row = setting_content_item(
            "settings-tun-interfaces-row",
            rust_i18n::t!("settings.tun.exclude_interface_label").into_owned(),
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.0))
                        .child(self.target(Field::ExcludeInterface, exclude_interface_field)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.0))
                        .child(self.target(Field::IncludeInterface, include_interface_field)),
                ),
            &tokens,
        );

        let apply_view = cx.weak_entity();
        let tun_busy = self.network.tun_saving;
        let apply_btn = Button::filled(
            "settings-tun-apply",
            rust_i18n::t!("settings.tun.apply").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .loading(tun_busy)
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_tun_form(window, cx);
            });
        });

        let defaults_view = cx.weak_entity();
        let defaults_btn = Button::tonal(
            "settings-tun-safe-defaults",
            rust_i18n::t!("settings.tun.safe_defaults").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .disabled(self.network.tun_saving)
        .on_activate(move |window, cx| {
            let _ = defaults_view.update(cx, |this, cx| {
                this.apply_tun_safe_defaults(window, cx);
            });
        });

        let mut action_content = div().w_full().flex().flex_col();
        if let Some(err) = self.network.tun_apply_error.as_ref() {
            action_content = action_content.child(
                div().pb(px(10.0)).child(
                    tonal_banner(
                        "settings-tun-apply-error",
                        err.clone(),
                        SemanticTone::Danger,
                    )
                    .icon(symbol_icon(Symbol::ERROR)),
                ),
            );
        }
        action_content = action_content.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(defaults_btn)
                .child(apply_btn),
        );
        let action_row = setting_content_item(
            "settings-tun-actions-row",
            rust_i18n::t!("settings.tun.apply").into_owned(),
            action_content,
            &tokens,
        );

        let runtime = self.store.read(cx).runtime().clone();
        let mut section = ListSection::segmented("settings-tun-list");
        if runtime.tun_enabled && runtime.system_proxy_enabled {
            let disable_commands = self.commands.clone();
            let disable_btn = Button::tonal(
                "settings-tun-disable-sysproxy",
                rust_i18n::t!("settings.tun.disable_sysproxy_action").into_owned(),
            )
            .size(ControlSize::Small)
            .on_activate(move |_, _| {
                disable_commands.set_system_proxy(false);
            });
            section = section.item(setting_content_item(
                "settings-tun-dual-takeover-row",
                rust_i18n::t!("settings.tun.dual_takeover_warning").into_owned(),
                tonal_banner(
                    "settings-tun-dual-takeover-warning",
                    rust_i18n::t!("settings.tun.dual_takeover_warning").into_owned(),
                    SemanticTone::Warning,
                )
                .icon(symbol_icon(Symbol::WARNING))
                .actions_content(disable_btn),
                &tokens,
            ));
        }

        section = section
            .item(setting_control_item(
                "settings-tun-stack-row",
                rust_i18n::t!("settings.tun.stack_label").into_owned(),
                self.target(Field::Stack, stack_selector),
                &tokens,
            ))
            .item(self.target_switch(Field::AutoRoute, auto_route_row))
            .item(self.target_switch(Field::StrictRoute, strict_route_row))
            .item(self.target_switch(Field::AutoDisableProxy, auto_disable_row))
            .item(mtu_iface_row)
            .item(routes_row)
            .item(interfaces_row)
            .item(action_row);

        editorial_list_section(
            rust_i18n::t!("settings.tun.title").into_owned(),
            None,
            section,
        )
        .into_any_element()
    }
}
