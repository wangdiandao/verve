use crate::features::settings::dns_query_sheet::DnsQuerySheet;
use crate::features::settings::dns_sheet::DnsYamlEditorSheet;
use crate::features::settings::validators::{
    format_list_entries, parse_hosts_entries, parse_list_entries,
};
use crate::features::settings::{
    Field, SettingsView, editorial_collapsible_colors, editorial_multiline_field,
    editorial_text_field, setting_content_item, setting_control_item, setting_switch_tile,
    tonal_banner,
};
use crate::shell::SideSheetSpec;
use crate::shell::nav::symbol_icon;
use gpui::{
    AppContext, Context, IntoElement, ParentElement, SharedString, Styled, Window, div, px,
};
use gpui_material::theme::{ColorRole, LogicalEdges};
use gpui_material::{Button, ControlSize, ListSection, SemanticTone, Switch, Text};
use gpui_material_symbols::Symbol;
use verve_core::SettingsSlice;
use verve_core::config::DnsConfig;
use verve_ui_kit::{
    EditorialHeader, ModeButtonGroup, ModeOption, editorial_collapsible, theme_tokens,
};

impl SettingsView {
    /// Returns the backend error from the most recent DNS save attempt, if any.
    #[must_use]
    pub fn dns_apply_error(&self) -> Option<&str> {
        self.kernel.dns_apply_error.as_deref()
    }

    /// Returns `true` while a DNS settings save is in flight.
    #[must_use]
    pub const fn is_dns_saving(&self) -> bool {
        self.kernel.dns_saving
    }

    /// Persists curated DNS form inputs into `SyncableConfig::dns`.
    pub fn apply_dns_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.kernel.dns_saving {
            return false;
        }
        let settings = self.store.read(cx).settings().clone();
        let (range_e, filter_e, def_ns_e, ns_e, dir_ns_e, fb_e, hosts_e) = {
            let inputs = self.kernel.ensure_inputs(&settings, window, cx);
            (
                inputs.dns_fake_ip_range.clone(),
                inputs.dns_fake_ip_filter.clone(),
                inputs.dns_default_nameserver.clone(),
                inputs.dns_nameserver.clone(),
                inputs.dns_direct_nameserver.clone(),
                inputs.dns_fallback.clone(),
                inputs.dns_hosts.clone(),
            )
        };

        let current_dns = &settings.syncable.dns;
        let next_dns = DnsConfig {
            enabled: current_dns.enabled,
            mode: "form".into(),
            enhanced_mode: current_dns.enhanced_mode.clone(),
            fake_ip_range: range_e.read(cx).value().trim().to_owned(),
            fake_ip_filter: parse_list_entries(filter_e.read(cx).value().as_ref()),
            default_nameserver: parse_list_entries(def_ns_e.read(cx).value().as_ref()),
            nameserver: parse_list_entries(ns_e.read(cx).value().as_ref()),
            direct_nameserver: parse_list_entries(dir_ns_e.read(cx).value().as_ref()),
            fallback: parse_list_entries(fb_e.read(cx).value().as_ref()),
            hosts: parse_hosts_entries(hosts_e.read(cx).value().as_ref()),
            raw_yaml: current_dns.raw_yaml.clone(),
            sniffer_enabled: current_dns.sniffer_enabled,
            respect_rules: current_dns.respect_rules,
            fallback_filter_geoip: current_dns.fallback_filter_geoip,
        };

        self.kernel.dns_apply_error = None;
        self.kernel.dns_saving = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_update_dns_settings(next_dns).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel.dns_saving = false;
                        match res {
                            Ok(()) => {
                                this.kernel.dns_apply_error = None;
                                this.kernel.dirty.dns_fake_ip_range = false;
                                this.kernel.dirty.dns_fake_ip_filter = false;
                                this.kernel.dirty.dns_default_nameserver = false;
                                this.kernel.dirty.dns_nameserver = false;
                                this.kernel.dirty.dns_direct_nameserver = false;
                                this.kernel.dirty.dns_fallback = false;
                                this.kernel.dirty.dns_hosts = false;
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.saved_toast").into_owned(),
                                );
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.kernel.dns_apply_error = Some(msg.clone());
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

    /// Resets curated DNS fields to [`DnsConfig::safe_defaults()`], keeping current enabled flag.
    pub fn apply_dns_safe_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.kernel.dns_saving {
            return;
        }
        let settings = self.store.read(cx).settings().clone();
        let (range_e, filter_e, def_ns_e, ns_e, dir_ns_e, fb_e, hosts_e) = {
            let inputs = self.kernel.ensure_inputs(&settings, window, cx);
            (
                inputs.dns_fake_ip_range.clone(),
                inputs.dns_fake_ip_filter.clone(),
                inputs.dns_default_nameserver.clone(),
                inputs.dns_nameserver.clone(),
                inputs.dns_direct_nameserver.clone(),
                inputs.dns_fallback.clone(),
                inputs.dns_hosts.clone(),
            )
        };

        let mut defaults = DnsConfig::safe_defaults();
        defaults.enabled = settings.syncable.dns.enabled;
        let defaults_for_ui = defaults.clone();

        self.kernel.dns_apply_error = None;
        self.kernel.dns_saving = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_update_dns_settings(defaults).await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel.dns_saving = false;
                        match res {
                            Ok(()) => {
                                this.kernel.dns_apply_error = None;
                                this.kernel.dirty.dns_fake_ip_range = false;
                                this.kernel.dirty.dns_fake_ip_filter = false;
                                this.kernel.dirty.dns_default_nameserver = false;
                                this.kernel.dirty.dns_nameserver = false;
                                this.kernel.dirty.dns_direct_nameserver = false;
                                this.kernel.dirty.dns_fallback = false;
                                this.kernel.dirty.dns_hosts = false;
                                range_e.update(cx, |s, cx| {
                                    s.set_value(defaults_for_ui.fake_ip_range.clone(), window, cx)
                                });
                                filter_e.update(cx, |s, cx| {
                                    s.set_value(
                                        format_list_entries(&defaults_for_ui.fake_ip_filter),
                                        window,
                                        cx,
                                    )
                                });
                                def_ns_e.update(cx, |s, cx| {
                                    s.set_value(
                                        format_list_entries(&defaults_for_ui.default_nameserver),
                                        window,
                                        cx,
                                    )
                                });
                                ns_e.update(cx, |s, cx| {
                                    s.set_value(
                                        format_list_entries(&defaults_for_ui.nameserver),
                                        window,
                                        cx,
                                    )
                                });
                                dir_ns_e.update(cx, |s, cx| {
                                    s.set_value(
                                        format_list_entries(&defaults_for_ui.direct_nameserver),
                                        window,
                                        cx,
                                    )
                                });
                                fb_e.update(cx, |s, cx| {
                                    s.set_value(
                                        format_list_entries(&defaults_for_ui.fallback),
                                        window,
                                        cx,
                                    )
                                });
                                hosts_e.update(cx, |s, cx| s.set_value("", window, cx));
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.saved_toast").into_owned(),
                                );
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.kernel.dns_apply_error = Some(msg.clone());
                                this.commands.notify_error(msg);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    /// Opens the scoped 680px `verve-editor` [`DnsYamlEditorSheet`] side sheet.
    pub fn open_dns_yaml_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let commands = self.commands.clone();
        let sheet = cx.new(|cx| DnsYamlEditorSheet::new(store, commands, window, cx));
        let sheet_weak = sheet.downgrade();
        let shell_guard = self.shell.clone();
        let spec = SideSheetSpec::new(
            rust_i18n::t!("settings.dns.yaml_sheet_title").into_owned(),
            sheet.into(),
        )
        .width(px(680.0))
        .before_close(move |window, cx| {
            let dirty = sheet_weak
                .read_with(cx, |sheet, cx| sheet.is_dirty(cx))
                .unwrap_or(false);
            if !dirty {
                return true;
            }
            shell_guard.confirm_discard_unsaved_sheet(window, cx);
            false
        });
        self.shell.open_sheet(spec, window, cx);
    }

    /// Opens the scoped 640px [`DnsQuerySheet`] side sheet for DNS queries and cache flushes.
    pub fn open_dns_query_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands.clone();
        let sheet = cx.new(|cx| DnsQuerySheet::new(commands, window, cx));
        let spec = SideSheetSpec::new(
            rust_i18n::t!("settings.dns.query.sheet_title").into_owned(),
            sheet.into(),
        )
        .width(px(640.0));
        self.shell.open_sheet(spec, window, cx);
    }

    pub(super) fn render_dns_override_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let dns = &settings.syncable.dns;
        let Some(inputs) = self.kernel.inputs.as_ref() else {
            return div().into_any_element();
        };

        let query_dns_view = cx.weak_entity();
        let query_dns_btn = Button::tonal(
            "settings-dns-open-query-sheet",
            rust_i18n::t!("settings.dns.query.open_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::SEARCH))
        .on_activate(move |window, cx| {
            let _ = query_dns_view.update(cx, |this, cx| {
                this.open_dns_query_sheet(window, cx);
            });
        });

        let edit_yaml_view = cx.weak_entity();
        let edit_yaml_btn = Button::tonal(
            "settings-dns-open-yaml-editor",
            rust_i18n::t!("settings.dns.edit_yaml_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CODE))
        .on_activate(move |window, cx| {
            let _ = edit_yaml_view.update(cx, |this, cx| {
                this.open_dns_yaml_sheet(window, cx);
            });
        });

        let header_actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(self.target(Field::DnsQuery, query_dns_btn))
            .child(self.target(Field::DnsYaml, edit_yaml_btn));

        let enable_cmd = self.commands.clone();
        let enable_dns = dns.clone();
        let switch_cmd = self.commands.clone();
        let switch_dns = dns.clone();
        let dns_enable_label: SharedString =
            rust_i18n::t!("settings.dns.enabled").into_owned().into();
        let dns_switch = Switch::new(
            "settings-dns-enabled",
            dns_enable_label.clone(),
            dns.enabled,
        )
        .show_label(false)
        .checked_icon(symbol_icon(Symbol::CHECK).size(px(14.0)))
        .on_change(move |enabled, _, _| {
            let mut next = switch_dns.clone();
            next.enabled = enabled;
            switch_cmd.update_dns_settings(next);
        });

        let current_mode = if dns.mode.eq_ignore_ascii_case("yaml") {
            "yaml"
        } else {
            "form"
        };
        let mode_cmd = self.commands.clone();
        let mode_dns = dns.clone();
        let mode_selector = ModeButtonGroup::new(
            "settings-dns-mode",
            rust_i18n::t!("settings.dns.mode_label").into_owned(),
            [
                ModeOption::new("form", rust_i18n::t!("settings.dns.mode.form").into_owned()),
                ModeOption::new("yaml", rust_i18n::t!("settings.dns.mode.yaml").into_owned()),
            ],
        )
        .size(ControlSize::Small)
        .track_color(Some(tokens.surface_container_high))
        .selected(current_mode)
        .on_change(move |selected, _, _| {
            let mut next = mode_dns.clone();
            next.mode = selected.as_ref().to_owned();
            mode_cmd.update_dns_settings(next);
        });

        let active_profile_has_dns_policy =
            self.store.read(cx).runtime().active_profile_has_dns_policy;
        let mut revealed_list = ListSection::segmented("settings-dns-form-list");
        if dns.enabled && active_profile_has_dns_policy {
            revealed_list = revealed_list.item(setting_content_item(
                "settings-dns-profile-policy-row",
                rust_i18n::t!("settings.dns.profile_policy_notice").into_owned(),
                tonal_banner(
                    "settings-dns-profile-policy-notice",
                    rust_i18n::t!("settings.dns.profile_policy_notice").into_owned(),
                    SemanticTone::Info,
                )
                .icon(symbol_icon(Symbol::INFO)),
                &tokens,
            ));
        }
        revealed_list = revealed_list.item(setting_control_item(
            "settings-dns-mode-row",
            rust_i18n::t!("settings.dns.mode_label").into_owned(),
            self.target(Field::DnsMode, mode_selector),
            &tokens,
        ));

        if current_mode == "form" {
            let current_enhanced = if dns.enhanced_mode.eq_ignore_ascii_case("redir-host") {
                "redir-host"
            } else {
                "fake-ip"
            };
            let enh_cmd = self.commands.clone();
            let enh_dns = dns.clone();
            let enhanced_selector = ModeButtonGroup::new(
                "settings-dns-enhanced-mode",
                rust_i18n::t!("settings.dns.enhanced_mode_label").into_owned(),
                [
                    ModeOption::new(
                        "fake-ip",
                        rust_i18n::t!("settings.dns.enhanced.fake_ip").into_owned(),
                    ),
                    ModeOption::new(
                        "redir-host",
                        rust_i18n::t!("settings.dns.enhanced.redir_host").into_owned(),
                    ),
                ],
            )
            .size(ControlSize::Small)
            .track_color(Some(tokens.surface_container_high))
            .selected(current_enhanced)
            .on_change(move |selected, _, _| {
                let mut next = enh_dns.clone();
                next.enhanced_mode = selected.as_ref().to_owned();
                enh_cmd.update_dns_settings(next);
            });

            let rr_cmd = self.commands.clone();
            let rr_dns = dns.clone();
            let respect_rules_row = setting_switch_tile(
                "settings-dns-respect-rules",
                rust_i18n::t!("settings.dns.respect_rules").into_owned(),
                dns.respect_rules,
                false,
                &tokens,
                move |enabled, _, _| {
                    let mut next = rr_dns.clone();
                    next.respect_rules = enabled;
                    rr_cmd.update_dns_settings(next);
                },
            );

            revealed_list = revealed_list
                .item(setting_control_item(
                    "settings-dns-enhanced-mode-row",
                    rust_i18n::t!("settings.dns.enhanced_mode_label").into_owned(),
                    self.target(Field::EnhancedMode, enhanced_selector),
                    &tokens,
                ))
                .item(self.target_switch(Field::RespectRules, respect_rules_row));

            if current_enhanced == "fake-ip" {
                let fake_ip_range_field = editorial_text_field(
                    "settings-dns-fake-ip-range",
                    rust_i18n::t!("settings.dns.fake_ip_range_label").into_owned(),
                    &inputs.dns_fake_ip_range,
                    &tokens,
                );
                let fake_ip_filter_field = editorial_text_field(
                    "settings-dns-fake-ip-filter",
                    rust_i18n::t!("settings.dns.fake_ip_filter_label").into_owned(),
                    &inputs.dns_fake_ip_filter,
                    &tokens,
                );
                revealed_list = revealed_list.item(setting_content_item(
                    "settings-dns-fake-ip-row",
                    rust_i18n::t!("settings.dns.fake_ip_range_label").into_owned(),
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
                                .child(self.target(Field::FakeIpRange, fake_ip_range_field)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(220.0))
                                .child(self.target(Field::FakeIpFilter, fake_ip_filter_field)),
                        ),
                    &tokens,
                ));
            }

            let default_ns_field = editorial_text_field(
                "settings-dns-default-ns",
                rust_i18n::t!("settings.dns.default_ns_label").into_owned(),
                &inputs.dns_default_nameserver,
                &tokens,
            );
            let nameserver_field = editorial_text_field(
                "settings-dns-nameserver",
                rust_i18n::t!("settings.dns.nameserver_label").into_owned(),
                &inputs.dns_nameserver,
                &tokens,
            );
            let direct_ns_field = editorial_text_field(
                "settings-dns-direct-ns",
                rust_i18n::t!("settings.dns.direct_ns_label").into_owned(),
                &inputs.dns_direct_nameserver,
                &tokens,
            );
            let fallback_field = editorial_text_field(
                "settings-dns-fallback",
                rust_i18n::t!("settings.dns.fallback_label").into_owned(),
                &inputs.dns_fallback,
                &tokens,
            );
            let hosts_field = editorial_multiline_field(
                "settings-dns-hosts",
                rust_i18n::t!("settings.dns.hosts_label").into_owned(),
                &inputs.dns_hosts,
                &tokens,
            );

            let apply_view = cx.weak_entity();
            let dns_busy = self.kernel.dns_saving;
            let apply_btn = Button::filled(
                "settings-dns-apply",
                rust_i18n::t!("settings.dns.apply").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::CHECK))
            .loading(dns_busy)
            .on_activate(move |window, cx| {
                let _ = apply_view.update(cx, |this, cx| {
                    this.apply_dns_form(window, cx);
                });
            });

            let defaults_view = cx.weak_entity();
            let defaults_btn = Button::tonal(
                "settings-dns-safe-defaults",
                rust_i18n::t!("settings.dns.safe_defaults").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::RESTART_ALT))
            .disabled(self.kernel.dns_saving)
            .on_activate(move |window, cx| {
                let _ = defaults_view.update(cx, |this, cx| {
                    this.apply_dns_safe_defaults(window, cx);
                });
            });

            let mut action_content = div().w_full().flex().flex_col();
            if let Some(err) = self.kernel.dns_apply_error.as_ref() {
                action_content = action_content.child(
                    div().pb(px(10.0)).child(
                        tonal_banner(
                            "settings-dns-apply-error",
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

            revealed_list = revealed_list
                .item(setting_content_item(
                    "settings-dns-primary-ns-row",
                    rust_i18n::t!("settings.dns.nameserver_label").into_owned(),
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
                                .child(self.target(Field::DefaultNs, default_ns_field)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(220.0))
                                .child(self.target(Field::Nameserver, nameserver_field)),
                        ),
                    &tokens,
                ))
                .item(setting_content_item(
                    "settings-dns-fallback-ns-row",
                    rust_i18n::t!("settings.dns.fallback_label").into_owned(),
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
                                .child(self.target(Field::DirectNs, direct_ns_field)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(220.0))
                                .child(self.target(Field::Fallback, fallback_field)),
                        ),
                    &tokens,
                ))
                .item(setting_content_item(
                    "settings-dns-hosts-row",
                    rust_i18n::t!("settings.dns.hosts_label").into_owned(),
                    self.target(Field::Hosts, hosts_field),
                    &tokens,
                ))
                .item(setting_content_item(
                    "settings-dns-actions-row",
                    rust_i18n::t!("settings.dns.apply").into_owned(),
                    action_content,
                    &tokens,
                ));
        }

        let dns_collapsible = editorial_collapsible(
            "settings-dns-override-collapsible",
            dns_enable_label.clone(),
            dns.enabled,
        )
        .header_content(
            Text::title_small(dns_enable_label)
                .emphasized(true)
                .color(ColorRole::OnSurface),
        )
        .show_indicator(false)
        .trailing(self.target(Field::Dns, dns_switch))
        .colors(editorial_collapsible_colors(&tokens))
        .content_padding(LogicalEdges::new(4.0, 10.0, 10.0, 10.0))
        .content(revealed_list)
        .on_open_change(move |enabled, _, _| {
            let mut next = enable_dns.clone();
            next.enabled = enabled;
            enable_cmd.update_dns_settings(next);
        });

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div().px(px(4.0)).child(
                    EditorialHeader::new(rust_i18n::t!("settings.dns.title").into_owned())
                        .section()
                        .trailing(header_actions),
                ),
            )
            .child(dns_collapsible)
            .into_any_element()
    }
}
