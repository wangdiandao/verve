//! Network & Takeover settings category: scoped form state, inbound proxy listener,
//! system proxy bypass, TUN core configuration, and privileged `verve-service` supervision.

use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    Styled, Subscription, Window, div, px,
};
use gpui_material::{
    Banner, Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ControlSize, SemanticTone,
    TextAreaState, TextField, TextFieldEvent, TextFieldState, TextFieldVariant,
};
use gpui_material_symbols::Symbol;
use verve_core::config::TunConfig;
use verve_core::{Revision, ServiceControlAction, ServiceStatus, SettingsSlice};
use verve_ui_kit::{
    HealthIndicator, InlineFieldRow, KernelHealthState, SectionCard, SwitchGroup, SwitchRow,
    segmented_group,
};

use super::SettingsView;
use super::validators::{
    format_list_entries, normalize_optional_text, normalize_tun_stack, parse_list_entries,
    sync_multiline_input, sync_single_input, validate_mixed_port,
    validate_sysproxy_guard_interval_secs, validate_tun_mtu,
};
use crate::shell::ConfirmDialogSpec;
use crate::shell::nav::symbol_icon;

#[derive(Debug, Default)]
pub(super) struct NetworkDirty {
    pub(super) mixed_port: bool,
    pub(super) sysproxy_guard_interval: bool,
    pub(super) bypass: bool,
    pub(super) tun_mtu: bool,
    pub(super) tun_dns_hijack: bool,
    pub(super) tun_exclude_routes: bool,
    pub(super) tun_interface: bool,
}

pub(super) struct NetworkInputs {
    pub(super) mixed_port: Entity<TextFieldState>,
    pub(super) sysproxy_guard_interval: Entity<TextFieldState>,
    pub(super) bypass: Entity<TextAreaState>,
    pub(super) tun_mtu: Entity<TextFieldState>,
    pub(super) tun_dns_hijack: Entity<TextFieldState>,
    pub(super) tun_exclude_routes: Entity<TextFieldState>,
    pub(super) tun_interface: Entity<TextFieldState>,
    _subs: Vec<Subscription>,
}

/// Scoped form state for the Network & Takeover settings category.
#[derive(Default)]
pub(super) struct NetworkSectionState {
    inputs: Option<NetworkInputs>,
    pub(super) dirty: NetworkDirty,
    pub(super) mixed_port_error: Option<String>,
    pub(super) sysproxy_guard_interval_error: Option<String>,
    pub(super) tun_mtu_error: Option<String>,
    synced_revision: Revision,
    synced_locale: String,
}

impl NetworkSectionState {
    pub(super) fn clear_dirty(&mut self) {
        self.dirty = NetworkDirty::default();
    }

    pub(super) fn ensure_inputs(
        &mut self,
        settings: &SettingsSlice,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> &NetworkInputs {
        let syncable = &settings.syncable;
        let local = &settings.local;
        let current_locale = rust_i18n::locale().to_string();

        if self.inputs.is_none() {
            let mixed_port = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(syncable.mixed_port.to_string())
                    .placeholder(
                        rust_i18n::t!("settings.network.mixed_port_placeholder").into_owned(),
                    )
            });
            let sysproxy_guard_interval = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(syncable.sysproxy_guard_interval_secs.to_string())
                    .placeholder(
                        rust_i18n::t!("settings.network.sysproxy_guard_interval_placeholder")
                            .into_owned(),
                    )
            });
            let bypass = cx.new(|cx| {
                TextAreaState::new(window, cx)
                    .auto_grow(2, 4)
                    .default_value(format_list_entries(&syncable.system_proxy_bypass))
                    .placeholder(rust_i18n::t!("settings.network.bypass_placeholder").into_owned())
            });
            let tun_mtu = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(syncable.tun.mtu.to_string())
                    .placeholder(rust_i18n::t!("settings.tun.mtu_placeholder").into_owned())
            });
            let tun_dns_hijack = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(format_list_entries(&syncable.tun.dns_hijack))
                    .placeholder(rust_i18n::t!("settings.tun.dns_hijack_placeholder").into_owned())
            });
            let tun_exclude_routes = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(format_list_entries(&syncable.tun.route_exclude_address))
                    .placeholder(
                        rust_i18n::t!("settings.tun.exclude_routes_placeholder").into_owned(),
                    )
            });
            let tun_interface = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(local.tun_interface_name.clone().unwrap_or_default())
                    .placeholder(rust_i18n::t!("settings.machine.tun_auto").into_owned())
            });

            let subs = vec![
                cx.subscribe(&mixed_port, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.network.dirty.mixed_port = true;
                        this.network.mixed_port_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &sysproxy_guard_interval,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.network.dirty.sysproxy_guard_interval = true;
                            this.network.sysproxy_guard_interval_error = None;
                            cx.notify();
                        }
                    },
                ),
                cx.subscribe(&bypass, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.network.dirty.bypass = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&tun_mtu, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.network.dirty.tun_mtu = true;
                        this.network.tun_mtu_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(&tun_dns_hijack, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.network.dirty.tun_dns_hijack = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&tun_exclude_routes, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.network.dirty.tun_exclude_routes = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&tun_interface, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.network.dirty.tun_interface = true;
                        cx.notify();
                    }
                }),
            ];

            self.synced_revision = settings.revision;
            self.synced_locale = current_locale;
            return self.inputs.insert(NetworkInputs {
                mixed_port,
                sysproxy_guard_interval,
                bypass,
                tun_mtu,
                tun_dns_hijack,
                tun_exclude_routes,
                tun_interface,
                _subs: subs,
            });
        }

        let inputs = self.inputs.as_ref().unwrap();
        if settings.revision != self.synced_revision {
            sync_single_input(
                &inputs.mixed_port,
                self.dirty.mixed_port,
                &syncable.mixed_port.to_string(),
                window,
                cx,
            );
            sync_single_input(
                &inputs.sysproxy_guard_interval,
                self.dirty.sysproxy_guard_interval,
                &syncable.sysproxy_guard_interval_secs.to_string(),
                window,
                cx,
            );
            sync_multiline_input(
                &inputs.bypass,
                self.dirty.bypass,
                &format_list_entries(&syncable.system_proxy_bypass),
                window,
                cx,
            );
            sync_single_input(
                &inputs.tun_mtu,
                self.dirty.tun_mtu,
                &syncable.tun.mtu.to_string(),
                window,
                cx,
            );
            sync_single_input(
                &inputs.tun_dns_hijack,
                self.dirty.tun_dns_hijack,
                &format_list_entries(&syncable.tun.dns_hijack),
                window,
                cx,
            );
            sync_single_input(
                &inputs.tun_exclude_routes,
                self.dirty.tun_exclude_routes,
                &format_list_entries(&syncable.tun.route_exclude_address),
                window,
                cx,
            );
            sync_single_input(
                &inputs.tun_interface,
                self.dirty.tun_interface,
                local.tun_interface_name.as_deref().unwrap_or(""),
                window,
                cx,
            );
            self.synced_revision = settings.revision;
        }
        if current_locale != self.synced_locale {
            inputs.tun_interface.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.machine.tun_auto").into_owned(),
                    window,
                    cx,
                );
            });
            self.synced_locale = current_locale;
        }
        inputs
    }
}

/// Resolves the [`KernelHealthState`] and localized pill label for a [`ServiceStatus`].
pub(super) fn service_status_badge(
    status: &ServiceStatus,
    service_mode_enabled: bool,
) -> (KernelHealthState, String) {
    match status {
        ServiceStatus::Available {
            running_pid: Some(pid),
        } => (
            KernelHealthState::Running,
            rust_i18n::t!("settings.service.status_available_pid", pid = pid).into_owned(),
        ),
        ServiceStatus::Available { running_pid: None } => (
            KernelHealthState::Running,
            rust_i18n::t!("settings.service.status_available").into_owned(),
        ),
        ServiceStatus::Unavailable { reason } => {
            let state = if service_mode_enabled && reason.is_some() {
                KernelHealthState::Fault
            } else {
                KernelHealthState::Stopped
            };
            (
                state,
                rust_i18n::t!("settings.service.status_unavailable").into_owned(),
            )
        }
        ServiceStatus::Unknown => (
            KernelHealthState::Stopped,
            rust_i18n::t!("settings.service.status_unknown").into_owned(),
        ),
    }
}

impl SettingsView {
    /// Returns the inline validation error for `mixed-port`, if any.
    pub fn mixed_port_error(&self) -> Option<&str> {
        self.network.mixed_port_error.as_deref()
    }

    /// Returns the inline validation error for System Proxy Guard interval, if any.
    pub fn sysproxy_guard_interval_error(&self) -> Option<&str> {
        self.network.sysproxy_guard_interval_error.as_deref()
    }

    /// Returns the inline validation error for TUN MTU, if any.
    pub fn tun_mtu_error(&self) -> Option<&str> {
        self.network.tun_mtu_error.as_deref()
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
        field.update(cx, |state, cx| state.set_value(value, window, cx));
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
        field.update(cx, |state, cx| state.set_value(value, window, cx));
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
        field.update(cx, |state, cx| state.set_value(value, window, cx));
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

    /// Validates inbound port, guard interval, & bypass inputs and persists network settings.
    pub fn apply_network_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let settings = self.store.read(cx).settings().clone();
        let (mixed_port_ent, guard_interval_ent, bypass_ent) = {
            let inputs = self.network.ensure_inputs(&settings, window, cx);
            (
                inputs.mixed_port.clone(),
                inputs.sysproxy_guard_interval.clone(),
                inputs.bypass.clone(),
            )
        };

        let port_raw = mixed_port_ent.read(cx).value();
        let Some(port) = validate_mixed_port(port_raw.as_ref()) else {
            self.network.mixed_port_error =
                Some(rust_i18n::t!("settings.network.mixed_port_invalid").into_owned());
            cx.notify();
            return false;
        };

        let syncable = &settings.syncable;
        let parsed_guard_interval = if syncable.sysproxy_guard_enabled {
            let raw = guard_interval_ent.read(cx).value();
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
        let formatted_bypass = format_list_entries(&bypass);

        self.network.mixed_port_error = None;
        self.network.sysproxy_guard_interval_error = None;
        self.network.dirty.mixed_port = false;
        self.network.dirty.sysproxy_guard_interval = false;
        self.network.dirty.bypass = false;

        mixed_port_ent.update(cx, |state, cx| {
            state.set_value(port.to_string(), window, cx)
        });
        if let Some(secs) = parsed_guard_interval {
            guard_interval_ent.update(cx, |state, cx| {
                state.set_value(secs.to_string(), window, cx)
            });
            if secs != syncable.sysproxy_guard_interval_secs {
                self.commands.set_sysproxy_guard(true, Some(secs));
            }
        }
        bypass_ent.update(cx, |state, cx| {
            state.set_value(formatted_bypass, window, cx)
        });

        self.commands
            .update_network_settings(port, syncable.allow_lan, syncable.ipv6, bypass);
        self.commands
            .notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
        cx.notify();
        true
    }

    /// Resets the system proxy bypass list to empty (system default) and persists immediately.
    pub fn reset_bypass(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.store.read(cx).settings().clone();
        let bypass_ent = self
            .network
            .ensure_inputs(&settings, window, cx)
            .bypass
            .clone();
        bypass_ent.update(cx, |state, cx| state.set_value("", window, cx));
        self.network.dirty.bypass = false;

        let syncable = &settings.syncable;
        self.commands.update_network_settings(
            syncable.mixed_port,
            syncable.allow_lan,
            syncable.ipv6,
            Vec::new(),
        );
        self.commands
            .notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
        cx.notify();
    }

    /// Validates TUN form fields and dispatches [`crate::bridge::CommandDispatcher::update_tun_settings`].
    pub fn apply_tun_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let settings = self.store.read(cx).settings().clone();
        let (mtu_ent, hijack_ent, exclude_ent, iface_ent) = {
            let inputs = self.network.ensure_inputs(&settings, window, cx);
            (
                inputs.tun_mtu.clone(),
                inputs.tun_dns_hijack.clone(),
                inputs.tun_exclude_routes.clone(),
                inputs.tun_interface.clone(),
            )
        };

        let mtu_raw = mtu_ent.read(cx).value();
        let Some(mtu) = validate_tun_mtu(mtu_raw.as_ref()) else {
            self.network.tun_mtu_error =
                Some(rust_i18n::t!("settings.tun.mtu_invalid").into_owned());
            cx.notify();
            return false;
        };

        let dns_hijack = parse_list_entries(hijack_ent.read(cx).value().as_ref());
        let route_exclude_address = parse_list_entries(exclude_ent.read(cx).value().as_ref());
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
        };

        self.network.tun_mtu_error = None;
        self.network.dirty.tun_mtu = false;
        self.network.dirty.tun_dns_hijack = false;
        self.network.dirty.tun_exclude_routes = false;
        self.network.dirty.tun_interface = false;

        mtu_ent.update(cx, |state, cx| state.set_value(mtu.to_string(), window, cx));
        hijack_ent.update(cx, |state, cx| {
            state.set_value(format_list_entries(&dns_hijack), window, cx)
        });
        exclude_ent.update(cx, |state, cx| {
            state.set_value(format_list_entries(&route_exclude_address), window, cx)
        });
        iface_ent.update(cx, |state, cx| {
            state.set_value(tun_interface_name.clone().unwrap_or_default(), window, cx)
        });

        self.commands
            .update_tun_settings(next_tun, tun_interface_name);
        self.commands
            .notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
        cx.notify();
        true
    }

    /// Populates [`TunConfig::safe_defaults()`], clears interface override, and persists immediately.
    pub fn apply_tun_safe_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.store.read(cx).settings().clone();
        let (mtu_ent, hijack_ent, exclude_ent, iface_ent) = {
            let inputs = self.network.ensure_inputs(&settings, window, cx);
            (
                inputs.tun_mtu.clone(),
                inputs.tun_dns_hijack.clone(),
                inputs.tun_exclude_routes.clone(),
                inputs.tun_interface.clone(),
            )
        };
        let defaults = TunConfig::safe_defaults();

        mtu_ent.update(cx, |state, cx| {
            state.set_value(defaults.mtu.to_string(), window, cx)
        });
        hijack_ent.update(cx, |state, cx| {
            state.set_value(format_list_entries(&defaults.dns_hijack), window, cx)
        });
        exclude_ent.update(cx, |state, cx| {
            state.set_value(
                format_list_entries(&defaults.route_exclude_address),
                window,
                cx,
            )
        });
        iface_ent.update(cx, |state, cx| state.set_value("", window, cx));

        self.network.tun_mtu_error = None;
        self.network.dirty.tun_mtu = false;
        self.network.dirty.tun_dns_hijack = false;
        self.network.dirty.tun_exclude_routes = false;
        self.network.dirty.tun_interface = false;

        self.commands.update_tun_settings(defaults, None);
        self.commands
            .notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
        cx.notify();
    }

    /// Opens the destructive confirmation dialog before uninstalling `verve-service`.
    pub fn request_service_uninstall(&self, window: &mut Window, cx: &mut gpui::App) {
        let commands = self.commands.clone();
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!("settings.service.uninstall_confirm_title").into_owned(),
            rust_i18n::t!("settings.service.uninstall_confirm_desc").into_owned(),
            rust_i18n::t!("settings.service.uninstall").into_owned(),
            move |_, _| {
                commands.service_action(ServiceControlAction::Uninstall);
            },
        )
        .destructive(true);
        self.shell.open_confirm(spec, window, cx);
    }

    pub(super) fn render_network_category(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let settings = self.store.read(cx).settings().clone();
        let _ = self.network.ensure_inputs(&settings, window, cx);

        div()
            .id("settings-category-network")
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(self.render_inbound_card(&settings, cx))
            .child(self.render_tun_card(&settings, cx))
            .child(self.render_service_card(&settings, cx))
    }

    fn render_inbound_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let syncable = &settings.syncable;
        let Some(inputs) = self.network.inputs.as_ref() else {
            return SectionCard::new();
        };

        let mut port_field = TextField::outlined(
            "settings-mixed-port",
            rust_i18n::t!("common.mixed_port").into_owned(),
            &inputs.mixed_port,
        );
        if let Some(err) = self.network.mixed_port_error.as_ref() {
            port_field = port_field.error(err.clone());
        }

        let lan_commands = self.commands.clone();
        let lan_port = syncable.mixed_port;
        let lan_ipv6 = syncable.ipv6;
        let lan_bypass = syncable.system_proxy_bypass.clone();
        let allow_lan_row = SwitchRow::new(
            "settings-allow-lan",
            rust_i18n::t!("settings.network.allow_lan").into_owned(),
            syncable.allow_lan,
        )
        .on_change(move |enabled, _, _| {
            lan_commands.update_network_settings(lan_port, enabled, lan_ipv6, lan_bypass.clone());
        });

        let ipv6_commands = self.commands.clone();
        let ipv6_port = syncable.mixed_port;
        let ipv6_allow_lan = syncable.allow_lan;
        let ipv6_bypass = syncable.system_proxy_bypass.clone();
        let ipv6_row = SwitchRow::new(
            "settings-ipv6",
            rust_i18n::t!("settings.network.ipv6").into_owned(),
            syncable.ipv6,
        )
        .on_change(move |enabled, _, _| {
            ipv6_commands.update_network_settings(
                ipv6_port,
                ipv6_allow_lan,
                enabled,
                ipv6_bypass.clone(),
            );
        });

        let default_bypass_commands = self.commands.clone();
        let default_bypass_row = SwitchRow::new(
            "settings-use-default-bypass",
            rust_i18n::t!("settings.network.use_default_bypass").into_owned(),
            syncable.use_default_bypass,
        )
        .on_change(move |enabled, _, _| {
            default_bypass_commands.set_use_default_bypass(enabled);
        });

        let guard_commands = self.commands.clone();
        let guard_row = SwitchRow::new(
            "settings-sysproxy-guard",
            rust_i18n::t!("settings.network.sysproxy_guard").into_owned(),
            syncable.sysproxy_guard_enabled,
        )
        .on_change(move |enabled, _, _| {
            guard_commands.set_sysproxy_guard(enabled, None);
        });

        let bypass_field = TextField::multiline(
            "settings-system-proxy-bypass",
            rust_i18n::t!("settings.network.bypass").into_owned(),
            &inputs.bypass,
        )
        .variant(TextFieldVariant::Outlined);

        let apply_view = cx.weak_entity();
        let apply_btn = Button::filled(
            "settings-network-apply",
            rust_i18n::t!("common.apply").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_network_form(window, cx);
            });
        });

        let reset_view = cx.weak_entity();
        let reset_bypass_btn = Button::outlined(
            "settings-bypass-reset",
            rust_i18n::t!("settings.network.reset_bypass").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .on_activate(move |window, cx| {
            let _ = reset_view.update(cx, |this, cx| {
                this.reset_bypass(window, cx);
            });
        });

        let mut card = SectionCard::new()
            .title(rust_i18n::t!("settings.network.title").into_owned())
            .child(div().w(px(240.0)).max_w_full().child(port_field))
            .child(
                SwitchGroup::new()
                    .row(allow_lan_row)
                    .row(ipv6_row)
                    .row(default_bypass_row)
                    .row(guard_row),
            );

        if syncable.sysproxy_guard_enabled {
            let mut interval_field = TextField::outlined(
                "settings-sysproxy-guard-interval",
                rust_i18n::t!("settings.network.sysproxy_guard_interval").into_owned(),
                &inputs.sysproxy_guard_interval,
            )
            .show_label(false);
            if let Some(err) = self.network.sysproxy_guard_interval_error.as_ref() {
                interval_field = interval_field.error(err.clone());
            }
            card = card.child(InlineFieldRow::new(
                rust_i18n::t!("settings.network.sysproxy_guard_interval").into_owned(),
                div().w(px(140.0)).max_w_full().child(interval_field),
            ));
        }

        card.child(bypass_field).child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(apply_btn)
                .child(reset_bypass_btn),
        )
    }

    fn render_tun_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tun = &settings.syncable.tun;
        let local_iface = settings.local.tun_interface_name.clone();
        let Some(inputs) = self.network.inputs.as_ref() else {
            return SectionCard::new();
        };

        let current_stack = normalize_tun_stack(&tun.stack).unwrap_or("mixed");
        let stack_commands = self.commands.clone();
        let stack_tun = tun.clone();
        let stack_iface = local_iface.clone();
        let stack_selector = segmented_group(
            ButtonGroup::connected(
                "settings-tun-stack",
                rust_i18n::t!("settings.tun.stack_label").into_owned(),
                [
                    ButtonGroupItem::new(
                        "system",
                        rust_i18n::t!("settings.tun.stack.system").into_owned(),
                    ),
                    ButtonGroupItem::new(
                        "gvisor",
                        rust_i18n::t!("settings.tun.stack.gvisor").into_owned(),
                    ),
                    ButtonGroupItem::new(
                        "mixed",
                        rust_i18n::t!("settings.tun.stack.mixed").into_owned(),
                    ),
                ],
            )
            .size(ControlSize::Small)
            .selection(ButtonGroupSelection::SingleRequired, [current_stack.into()])
            .on_change(move |selected, _, _| {
                if let Some(first) = selected.first()
                    && let Some(stack) = normalize_tun_stack(first.as_ref())
                {
                    let mut next = stack_tun.clone();
                    next.stack = stack.to_owned();
                    stack_commands.update_tun_settings(next, stack_iface.clone());
                }
            }),
        );

        let auto_route_commands = self.commands.clone();
        let auto_route_tun = tun.clone();
        let auto_route_iface = local_iface.clone();
        let auto_route_row = SwitchRow::new(
            "settings-tun-auto-route",
            rust_i18n::t!("settings.tun.auto_route").into_owned(),
            tun.auto_route,
        )
        .on_change(move |enabled, _, _| {
            let mut next = auto_route_tun.clone();
            next.auto_route = enabled;
            auto_route_commands.update_tun_settings(next, auto_route_iface.clone());
        });

        let strict_route_commands = self.commands.clone();
        let strict_route_tun = tun.clone();
        let strict_route_iface = local_iface;
        let strict_route_row = SwitchRow::new(
            "settings-tun-strict-route",
            rust_i18n::t!("settings.tun.strict_route").into_owned(),
            tun.strict_route,
        )
        .on_change(move |enabled, _, _| {
            let mut next = strict_route_tun.clone();
            next.strict_route = enabled;
            strict_route_commands.update_tun_settings(next, strict_route_iface.clone());
        });

        let auto_disable_commands = self.commands.clone();
        let auto_disable_row = SwitchRow::new(
            "settings-tun-auto-disable-sysproxy",
            rust_i18n::t!("settings.tun.auto_disable_sysproxy").into_owned(),
            settings.syncable.auto_disable_sysproxy_on_tun,
        )
        .on_change(move |enabled, _, _| {
            auto_disable_commands.set_auto_disable_sysproxy_on_tun(enabled);
        });

        let mut mtu_field = TextField::outlined(
            "settings-tun-mtu",
            rust_i18n::t!("settings.tun.mtu_label").into_owned(),
            &inputs.tun_mtu,
        );
        if let Some(err) = self.network.tun_mtu_error.as_ref() {
            mtu_field = mtu_field.error(err.clone());
        }

        let dns_hijack_field = TextField::outlined(
            "settings-tun-dns-hijack",
            rust_i18n::t!("settings.tun.dns_hijack_label").into_owned(),
            &inputs.tun_dns_hijack,
        );

        let exclude_routes_field = TextField::outlined(
            "settings-tun-exclude-routes",
            rust_i18n::t!("settings.tun.exclude_routes_label").into_owned(),
            &inputs.tun_exclude_routes,
        );

        let interface_field = TextField::outlined(
            "settings-tun-interface",
            rust_i18n::t!("settings.tun.interface_label").into_owned(),
            &inputs.tun_interface,
        );

        let apply_view = cx.weak_entity();
        let apply_btn = Button::filled(
            "settings-tun-apply",
            rust_i18n::t!("settings.tun.apply").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_tun_form(window, cx);
            });
        });

        let defaults_view = cx.weak_entity();
        let defaults_btn = Button::outlined(
            "settings-tun-safe-defaults",
            rust_i18n::t!("settings.tun.safe_defaults").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .on_activate(move |window, cx| {
            let _ = defaults_view.update(cx, |this, cx| {
                this.apply_tun_safe_defaults(window, cx);
            });
        });

        SectionCard::new()
            .title(rust_i18n::t!("settings.tun.title").into_owned())
            .child(InlineFieldRow::new(
                rust_i18n::t!("settings.tun.stack_label").into_owned(),
                stack_selector,
            ))
            .child(
                SwitchGroup::new()
                    .row(auto_route_row)
                    .row(strict_route_row)
                    .row(auto_disable_row),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(12.0))
                    .child(div().w(px(200.0)).max_w_full().child(mtu_field))
                    .child(div().flex_1().min_w(px(200.0)).child(interface_field)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(12.0))
                    .child(div().flex_1().min_w(px(220.0)).child(dns_hijack_field))
                    .child(div().flex_1().min_w(px(220.0)).child(exclude_routes_field)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(apply_btn)
                    .child(defaults_btn),
            )
    }

    fn render_service_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let local = &settings.local;
        let service_status = self.store.read(cx).runtime().service_status.clone();

        let (health_state, health_label) =
            service_status_badge(&service_status, local.service_mode_enabled);

        let unavailable_reason = match &service_status {
            ServiceStatus::Unavailable { reason: Some(msg) } if !msg.trim().is_empty() => {
                Some(msg.clone())
            }
            _ => None,
        };

        let mode_commands = self.commands.clone();
        let service_mode_row = SwitchRow::new(
            "settings-service-mode",
            rust_i18n::t!("settings.machine.service_mode").into_owned(),
            local.service_mode_enabled,
        )
        .on_change(move |enabled, _, _| {
            mode_commands.set_service_mode(enabled);
        });

        let check_commands = self.commands.clone();
        let check_btn = Button::outlined(
            "settings-service-check",
            rust_i18n::t!("settings.service.check_status").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::REFRESH))
        .on_activate(move |_, _| {
            check_commands.service_action(ServiceControlAction::CheckStatus);
        });

        let install_commands = self.commands.clone();
        let install_btn = Button::tonal(
            "settings-service-install",
            rust_i18n::t!("settings.service.install").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::DOWNLOAD))
        .on_activate(move |_, _| {
            install_commands.service_action(ServiceControlAction::Install);
        });

        let uninstall_view = cx.weak_entity();
        let uninstall_btn = Button::outlined(
            "settings-service-uninstall",
            rust_i18n::t!("settings.service.uninstall").into_owned(),
        )
        .size(ControlSize::Small)
        .tone(SemanticTone::Danger)
        .leading_icon(symbol_icon(Symbol::DELETE))
        .on_activate(move |window, cx| {
            let _ = uninstall_view.update(cx, |this, cx| {
                this.request_service_uninstall(window, cx);
            });
        });

        let mut card = SectionCard::new()
            .title(rust_i18n::t!("settings.service.title").into_owned())
            .header_trailing(HealthIndicator::new(health_state).label(health_label))
            .child(SwitchGroup::new().row(service_mode_row));

        if let Some(reason) = unavailable_reason {
            card = card.child(
                Banner::new("settings-service-unavailable-detail", reason)
                    .title(rust_i18n::t!("settings.service.unavailable_reason_title").into_owned())
                    .tone(SemanticTone::Warning)
                    .icon(symbol_icon(Symbol::SHIELD)),
            );
        }

        card.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(check_btn)
                .child(install_btn)
                .child(uninstall_btn),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_service_status_variants_to_health_states() {
        let (state, _) = service_status_badge(&ServiceStatus::Unknown, false);
        assert_eq!(state, KernelHealthState::Stopped);

        let (state, _) = service_status_badge(
            &ServiceStatus::Available {
                running_pid: Some(4242),
            },
            true,
        );
        assert_eq!(state, KernelHealthState::Running);

        let (state, _) =
            service_status_badge(&ServiceStatus::Available { running_pid: None }, false);
        assert_eq!(state, KernelHealthState::Running);

        let (state, _) = service_status_badge(
            &ServiceStatus::Unavailable {
                reason: Some("pipe not found".into()),
            },
            true,
        );
        assert_eq!(state, KernelHealthState::Fault);

        let (state, _) = service_status_badge(
            &ServiceStatus::Unavailable {
                reason: Some("pipe not found".into()),
            },
            false,
        );
        assert_eq!(state, KernelHealthState::Stopped);
    }
}
