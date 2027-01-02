use crate::features::settings::validators::{
    format_list_entries, parse_list_entries, reset_single_input, validate_mixed_port,
    validate_sysproxy_guard_interval_secs,
};
use crate::features::settings::{
    Field, SettingsView, editorial_collapsible_colors, editorial_list_section,
    editorial_multiline_field, editorial_number_input, editorial_text_field, setting_content_item,
    setting_control_item, setting_switch_tile, tonal_banner, validation_error_pill,
};
use crate::shell::nav::symbol_icon;
use gpui::{Context, IntoElement, ParentElement, SharedString, Styled, Window, div, px};
use gpui_material::theme::{ColorRole, LogicalEdges};
use gpui_material::{Button, ControlSize, ListSection, SemanticTone, Switch, Text};
use gpui_material_symbols::Symbol;
use verve_core::SettingsSlice;
use verve_ui_kit::{
    ModeButtonGroup, ModeOption, TonalPill, TonalPillTone, editorial_collapsible, theme_tokens,
};

impl SettingsView {
    /// Returns the inline validation error for `mixed-port`, if any.
    pub fn mixed_port_error(&self) -> Option<&str> {
        self.network.mixed_port_error.as_deref()
    }

    /// Returns the inline validation error for System Proxy Guard interval, if any.
    pub fn sysproxy_guard_interval_error(&self) -> Option<&str> {
        self.network.sysproxy_guard_interval_error.as_deref()
    }

    /// Returns the backend error from the most recent Network form save attempt, if any.
    #[must_use]
    pub fn network_apply_error(&self) -> Option<&str> {
        self.network.network_apply_error.as_deref()
    }

    /// Returns `true` while an inbound network settings update is in flight.
    #[must_use]
    pub const fn is_network_saving(&self) -> bool {
        self.network.network_saving
    }

    /// Updates the `mixed-port` draft input programmatically (primarily for headless tests).
    pub fn set_mixed_port_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let field = self
            .network
            .ensure_inputs(&settings, window, cx)
            .mixed_port
            .clone();
        let value = value.into();
        field.update(cx, |state, cx| state.set_text(value, window, cx));
        self.network.dirty.mixed_port = true;
        self.network.mixed_port_error = None;
        cx.notify();
    }

    /// Updates the System Proxy Guard interval draft input programmatically.
    pub fn set_sysproxy_guard_interval_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let field = self
            .network
            .ensure_inputs(&settings, window, cx)
            .sysproxy_guard_interval
            .clone();
        let value = value.into();
        field.update(cx, |state, cx| state.set_text(value, window, cx));
        self.network.dirty.sysproxy_guard_interval = true;
        self.network.sysproxy_guard_interval_error = None;
        cx.notify();
    }

    /// Updates the system proxy bypass draft input programmatically.
    pub fn set_bypass_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let field = self
            .network
            .ensure_inputs(&settings, window, cx)
            .bypass
            .clone();
        let value = value.into();
        field.update(cx, |state, cx| state.set_value(value, window, cx));
        self.network.dirty.bypass = true;
        cx.notify();
    }

    /// Validates inbound port, guard interval, & bypass inputs and persists network settings.
    pub fn apply_network_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.network.network_saving {
            return false;
        }
        let settings = self.store.read(cx).settings().clone();
        let (mixed_port_ent, guard_interval_ent, bypass_ent, pac_ent) = {
            let inputs = self.network.ensure_inputs(&settings, window, cx);
            (
                inputs.mixed_port.clone(),
                inputs.sysproxy_guard_interval.clone(),
                inputs.bypass.clone(),
                inputs.pac.clone(),
            )
        };

        let pac = if self.network.pac_mode {
            let Ok(url) =
                verve_core::config::PacUrl::try_from(pac_ent.read(cx).value().to_string())
            else {
                self.network.pac_invalid = true;
                cx.notify();
                return false;
            };
            Some(url)
        } else {
            None
        };
        let pac_changed = pac != settings.local.system_proxy_pac_url;
        let pac_mode = pac.is_some();
        let port_raw = mixed_port_ent.read(cx).text(cx);
        let Some(port) = validate_mixed_port(port_raw.as_ref()) else {
            self.network.mixed_port_error =
                Some(rust_i18n::t!("settings.network.mixed_port_invalid").into_owned());
            cx.notify();
            return false;
        };

        let syncable = &settings.syncable;
        let parsed_guard_interval = if syncable.sysproxy_guard_enabled {
            let raw = guard_interval_ent.read(cx).text(cx);
            let Some(secs) = validate_sysproxy_guard_interval_secs(raw.as_ref()) else {
                self.network.sysproxy_guard_interval_error = Some(
                    rust_i18n::t!("settings.network.sysproxy_guard_interval_invalid").into_owned(),
                );
                cx.notify();
                return false;
            };
            Some(secs)
        } else {
            None
        };

        let bypass_raw = bypass_ent.read(cx).value();
        let bypass = parse_list_entries(bypass_raw.as_ref());
        let network_changed = port != syncable.mixed_port || bypass != syncable.system_proxy_bypass;
        let formatted_bypass = format_list_entries(&bypass);
        let allow_lan = syncable.allow_lan;
        let ipv6 = syncable.ipv6;
        let guard_interval_update =
            parsed_guard_interval.filter(|&secs| secs != syncable.sysproxy_guard_interval_secs);

        self.network.mixed_port_error = None;
        self.network.sysproxy_guard_interval_error = None;
        self.network.network_apply_error = None;
        self.network.network_saving = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let mut res = if network_changed {
                    commands
                        .request_update_network_settings(port, allow_lan, ipv6, bypass)
                        .await
                } else {
                    Ok(())
                };
                if res.is_ok() && pac_changed {
                    res = commands.request_system_proxy_pac(pac).await;
                }
                if res.is_ok()
                    && let Some(secs) = guard_interval_update
                {
                    res = commands
                        .request_update_sysproxy_policy(None, Some(true), Some(secs), None)
                        .await;
                }
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.network.network_saving = false;
                        match res {
                            Ok(()) => {
                                this.network.network_apply_error = None;
                                this.network.dirty.pac = false;
                                this.network.pac_invalid = false;
                                if !pac_mode {
                                    reset_single_input(&pac_ent, "", window, cx);
                                }
                                this.network.dirty.mixed_port = false;
                                this.network.dirty.sysproxy_guard_interval = false;
                                this.network.dirty.bypass = false;
                                mixed_port_ent.update(cx, |state, cx| {
                                    state.set_value(f64::from(port), window, cx)
                                });
                                if let Some(secs) = parsed_guard_interval {
                                    guard_interval_ent.update(cx, |state, cx| {
                                        state.set_value(secs as f64, window, cx)
                                    });
                                }
                                bypass_ent.update(cx, |state, cx| {
                                    state.set_value(formatted_bypass, window, cx)
                                });
                                let dropped =
                                    &this.store.read(cx).runtime().sysproxy_bypass_dropped;
                                if pac_mode || dropped.is_empty() {
                                    this.commands.notify_info(
                                        rust_i18n::t!("settings.saved_toast").into_owned(),
                                    );
                                } else {
                                    // Saved, but some entries cannot be applied by the OS proxy.
                                    this.commands.notify_error(bypass_dropped_warning(dropped));
                                }
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.network.network_apply_error = Some(msg.clone());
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

    /// Resets the system proxy bypass list to empty (system default) and persists immediately.
    pub fn reset_bypass(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.network.network_saving {
            return;
        }
        let settings = self.store.read(cx).settings().clone();
        let bypass_ent = self
            .network
            .ensure_inputs(&settings, window, cx)
            .bypass
            .clone();

        let syncable = &settings.syncable;
        let mixed_port = syncable.mixed_port;
        let allow_lan = syncable.allow_lan;
        let ipv6 = syncable.ipv6;

        self.network.network_apply_error = None;
        self.network.network_saving = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_update_network_settings(mixed_port, allow_lan, ipv6, Vec::new())
                    .await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.network.network_saving = false;
                        match res {
                            Ok(()) => {
                                this.network.network_apply_error = None;
                                this.network.dirty.bypass = false;
                                bypass_ent.update(cx, |state, cx| state.set_value("", window, cx));
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.saved_toast").into_owned(),
                                );
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.network.network_apply_error = Some(msg.clone());
                                let committed = format_list_entries(
                                    &this.store.read(cx).settings().syncable.system_proxy_bypass,
                                );
                                this.network.dirty.bypass = false;
                                bypass_ent
                                    .update(cx, |state, cx| state.set_value(committed, window, cx));
                                this.commands.notify_error(msg);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    pub(super) fn render_inbound_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let syncable = &settings.syncable;
        let Some(inputs) = self.network.inputs.as_ref() else {
            return div().into_any_element();
        };

        let port_field = editorial_number_input(
            "settings-mixed-port",
            rust_i18n::t!("common.mixed_port").into_owned(),
            &inputs.mixed_port,
            &tokens,
        )
        .placeholder(rust_i18n::t!("settings.network.mixed_port_placeholder").into_owned())
        .show_label(false)
        .invalid(self.network.mixed_port_error.is_some());

        let mut port_content = div().w_full().flex().flex_col().gap(px(8.0)).child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    Text::title_small(rust_i18n::t!("common.mixed_port").into_owned())
                        .emphasized(true)
                        .color(ColorRole::OnSurface),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(TonalPill::new(":").tone(TonalPillTone::Primary))
                        .child(
                            div()
                                .w(px(176.0))
                                .max_w_full()
                                .child(self.target(Field::MixedPort, port_field)),
                        ),
                ),
        );
        if let Some(err) = self.network.mixed_port_error.as_ref() {
            port_content = port_content.child(validation_error_pill(err.clone()));
        }
        let port_row = setting_content_item(
            "settings-mixed-port-row",
            rust_i18n::t!("common.mixed_port").into_owned(),
            port_content,
            &tokens,
        );

        let lan_commands = self.commands.clone();
        let lan_port = syncable.mixed_port;
        let lan_ipv6 = syncable.ipv6;
        let lan_bypass = syncable.system_proxy_bypass.clone();
        let allow_lan_row = setting_switch_tile(
            "settings-allow-lan",
            rust_i18n::t!("settings.network.allow_lan").into_owned(),
            syncable.allow_lan,
            false,
            &tokens,
            move |enabled, _, _| {
                lan_commands.update_network_settings(
                    lan_port,
                    enabled,
                    lan_ipv6,
                    lan_bypass.clone(),
                );
            },
        );

        let ipv6_commands = self.commands.clone();
        let ipv6_port = syncable.mixed_port;
        let ipv6_allow_lan = syncable.allow_lan;
        let ipv6_bypass = syncable.system_proxy_bypass.clone();
        let ipv6_row = setting_switch_tile(
            "settings-ipv6",
            rust_i18n::t!("settings.network.ipv6").into_owned(),
            syncable.ipv6,
            false,
            &tokens,
            move |enabled, _, _| {
                ipv6_commands.update_network_settings(
                    ipv6_port,
                    ipv6_allow_lan,
                    enabled,
                    ipv6_bypass.clone(),
                );
            },
        );

        let default_bypass_commands = self.commands.clone();
        let default_bypass_row = setting_switch_tile(
            "settings-use-default-bypass",
            rust_i18n::t!("settings.network.use_default_bypass").into_owned(),
            syncable.use_default_bypass,
            false,
            &tokens,
            move |enabled, _, _| {
                default_bypass_commands.set_use_default_bypass(enabled);
            },
        );

        // Progressive disclosure: native borderless two-way Collapsible for System Proxy Guard interval.
        let guard_commands = self.commands.clone();
        let guard_switch_commands = self.commands.clone();
        let guard_label: SharedString = rust_i18n::t!("settings.network.sysproxy_guard")
            .into_owned()
            .into();
        let guard_switch = Switch::new(
            "settings-sysproxy-guard",
            guard_label.clone(),
            syncable.sysproxy_guard_enabled,
        )
        .show_label(false)
        .checked_icon(symbol_icon(Symbol::CHECK).size(px(14.0)))
        .on_change(move |enabled, _, _| {
            guard_switch_commands.set_sysproxy_guard(enabled, None);
        });

        let interval_field = editorial_number_input(
            "settings-sysproxy-guard-interval",
            rust_i18n::t!("settings.network.sysproxy_guard_interval").into_owned(),
            &inputs.sysproxy_guard_interval,
            &tokens,
        )
        .placeholder(
            rust_i18n::t!("settings.network.sysproxy_guard_interval_placeholder").into_owned(),
        )
        .show_label(false)
        .invalid(self.network.sysproxy_guard_interval_error.is_some());

        let mut guard_body = div().w_full().flex().flex_col().gap(px(8.0)).child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    Text::body_medium(
                        rust_i18n::t!("settings.network.sysproxy_guard_interval").into_owned(),
                    )
                    .emphasized(true)
                    .color(ColorRole::OnSurfaceVariant),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .w(px(164.0))
                                .max_w_full()
                                .child(self.target(Field::GuardInterval, interval_field)),
                        )
                        .child(TonalPill::new("s").tone(TonalPillTone::Secondary)),
                ),
        );
        if let Some(err) = self.network.sysproxy_guard_interval_error.as_ref() {
            guard_body = guard_body.child(validation_error_pill(err.clone()));
        }

        let guard_collapsible = editorial_collapsible(
            "settings-sysproxy-guard-collapsible",
            guard_label.clone(),
            syncable.sysproxy_guard_enabled,
        )
        .header_content(
            Text::title_small(guard_label)
                .emphasized(true)
                .color(ColorRole::OnSurface),
        )
        .show_indicator(false)
        .trailing(self.target(Field::Guard, guard_switch))
        .colors(editorial_collapsible_colors(&tokens))
        .content_padding(LogicalEdges::new(4.0, 20.0, 14.0, 20.0))
        .content(guard_body)
        .on_open_change(move |enabled, _, _| {
            guard_commands.set_sysproxy_guard(enabled, None);
        });

        let bypass_field = editorial_multiline_field(
            "settings-system-proxy-bypass",
            rust_i18n::t!("settings.network.bypass").into_owned(),
            &inputs.bypass,
            &tokens,
        );
        let dropped_bypass = self
            .store
            .read(cx)
            .runtime()
            .sysproxy_bypass_dropped
            .clone();

        let mut bypass_content = div()
            .w_full()
            .flex()
            .flex_col()
            .child(self.target(Field::Bypass, bypass_field));
        if !dropped_bypass.is_empty() {
            bypass_content = bypass_content.child(
                div().pt(px(10.0)).child(
                    tonal_banner(
                        "settings-bypass-dropped-warning",
                        bypass_dropped_warning(&dropped_bypass),
                        SemanticTone::Warning,
                    )
                    .icon(symbol_icon(Symbol::WARNING)),
                ),
            );
        }
        let bypass_row = setting_content_item(
            "settings-system-proxy-bypass-row",
            rust_i18n::t!("settings.network.bypass").into_owned(),
            bypass_content,
            &tokens,
        );

        let apply_view = cx.weak_entity();
        let apply_busy = self.network.network_saving;
        let apply_btn = Button::filled(
            "settings-network-apply",
            rust_i18n::t!("common.apply").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .loading(apply_busy)
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_network_form(window, cx);
            });
        });

        let reset_view = cx.weak_entity();
        let reset_bypass_btn = Button::tonal(
            "settings-bypass-reset",
            rust_i18n::t!("settings.network.reset_bypass").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .disabled(self.network.network_saving)
        .on_activate(move |window, cx| {
            let _ = reset_view.update(cx, |this, cx| {
                this.reset_bypass(window, cx);
            });
        });

        let mut action_content = div().w_full().flex().flex_col();
        if let Some(err) = self.network.network_apply_error.as_ref() {
            action_content = action_content.child(
                div().pb(px(10.0)).child(
                    tonal_banner(
                        "settings-network-apply-error",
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
                .children((!self.network.pac_mode).then_some(reset_bypass_btn))
                .child(apply_btn),
        );
        let action_row = setting_content_item(
            "settings-network-actions-row",
            rust_i18n::t!("common.apply").into_owned(),
            action_content,
            &tokens,
        );

        let primary_list = ListSection::segmented("settings-network-list")
            .item(port_row)
            .item(self.target_switch(Field::AllowLan, allow_lan_row))
            .item(self.target_switch(Field::Ipv6, ipv6_row));

        let mut proxy = ListSection::segmented("settings-network-bypass-list");
        if cfg!(windows) {
            let title = rust_i18n::t!("settings.network.proxy_mode").into_owned();
            let weak = cx.weak_entity();
            let selector = ModeButtonGroup::new(
                "settings-proxy-target",
                title.clone(),
                [
                    ModeOption::new(
                        "fixed",
                        rust_i18n::t!("settings.network.fixed_proxy").into_owned(),
                    )
                    .disabled(apply_busy),
                    ModeOption::new("pac", "PAC").disabled(apply_busy),
                ],
            )
            .size(ControlSize::Small)
            .track_color(Some(tokens.surface_container_high))
            .selected(if self.network.pac_mode {
                "pac"
            } else {
                "fixed"
            })
            .on_change(move |selected, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.network.pac_mode = selected.as_ref() == "pac";
                    this.network.dirty.pac = true;
                    this.network.pac_invalid = false;
                    cx.notify();
                });
            });
            proxy = proxy.item(setting_control_item(
                "settings-proxy-mode-row",
                title,
                self.target(Field::ProxyTarget, selector),
                &tokens,
            ));
        }
        if self.network.pac_mode {
            let title = rust_i18n::t!("settings.network.pac_url").into_owned();
            let mut content = div().w_full().flex().flex_col().gap(px(8.)).child(
                editorial_text_field("settings-pac-url", title.clone(), &inputs.pac, &tokens)
                    .invalid(self.network.pac_invalid),
            );
            if self.network.pac_invalid {
                content = content.child(validation_error_pill(
                    rust_i18n::t!("settings.network.pac_invalid").into_owned(),
                ));
            }
            proxy = proxy.item(setting_content_item(
                "settings-pac-url-row",
                title,
                content,
                &tokens,
            ));
        } else {
            proxy = proxy
                .item(self.target_switch(Field::DefaultBypass, default_bypass_row))
                .item(bypass_row);
        }
        let bypass_list = proxy.item(action_row);
        #[cfg(windows)]
        let bypass_list = {
            let weak = cx.weak_entity();
            let check = Button::tonal(
                "settings-uwp",
                rust_i18n::t!("settings.network.uwp.check").into_owned(),
            )
            .size(ControlSize::Small)
            .on_activate(move |window, cx| {
                let _ = weak.update(cx, |this, cx| this.open_uwp(window, cx));
            });
            bypass_list.item(setting_control_item(
                "settings-uwp-row",
                rust_i18n::t!("settings.network.uwp.title").into_owned(),
                self.target(Field::Uwp, check),
                &tokens,
            ))
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(editorial_list_section(
                rust_i18n::t!("settings.network.title").into_owned(),
                None,
                primary_list,
            ))
            .child(guard_collapsible)
            .child(bypass_list)
            .into_any_element()
    }
}

/// Localized warning listing bypass entries the host OS proxy cannot express (and ignores).
fn bypass_dropped_warning(dropped: &[String]) -> String {
    rust_i18n::t!(
        "settings.network.bypass_dropped",
        entries = dropped.join(", ")
    )
    .into_owned()
}
