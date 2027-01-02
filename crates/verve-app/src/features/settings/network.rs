//! Network & Takeover settings category: scoped form state, inbound proxy listener,
//! system proxy bypass, TUN core configuration, and privileged `verve-service` supervision.

mod inbound;
mod service;
mod tun;

use super::SettingsView;
use super::edits::{on_number_change, on_text_change};
use super::validators::{
    format_list_entries, reset_multiline_input, reset_number_input, reset_single_input,
    sync_multiline_input, sync_number_input, sync_single_input,
};
use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Styled,
    Subscription, Window, div, px,
};
use gpui_material::{NumberInputState, TextAreaState, TextFieldState};
use verve_core::config::{
    MAX_SYSPROXY_GUARD_INTERVAL_SECS, MIN_SYSPROXY_GUARD_INTERVAL_SECS, MIN_TUN_MTU,
};
use verve_core::{Revision, SettingsSlice};

#[derive(Debug, Default)]
struct NetworkDirty {
    pac: bool,
    mixed_port: bool,
    sysproxy_guard_interval: bool,
    bypass: bool,
    tun_mtu: bool,
    tun_dns_hijack: bool,
    tun_exclude_routes: bool,
    tun_exclude_interface: bool,
    tun_include_interface: bool,
    tun_interface: bool,
}

impl NetworkDirty {
    const fn any_inbound(&self) -> bool {
        self.pac || self.mixed_port || self.sysproxy_guard_interval || self.bypass
    }

    const fn any_tun(&self) -> bool {
        self.tun_mtu
            || self.tun_dns_hijack
            || self.tun_exclude_routes
            || self.tun_exclude_interface
            || self.tun_include_interface
            || self.tun_interface
    }

    const fn any(&self) -> bool {
        self.any_inbound() || self.any_tun()
    }
}

struct NetworkInputs {
    pac: Entity<TextFieldState>,
    mixed_port: Entity<NumberInputState>,
    sysproxy_guard_interval: Entity<NumberInputState>,
    bypass: Entity<TextAreaState>,
    tun_mtu: Entity<NumberInputState>,
    tun_dns_hijack: Entity<TextFieldState>,
    tun_exclude_routes: Entity<TextFieldState>,
    tun_exclude_interface: Entity<TextFieldState>,
    tun_include_interface: Entity<TextFieldState>,
    tun_interface: Entity<TextFieldState>,
    _subs: Vec<Subscription>,
}

/// Scoped form state for the Network & Takeover settings category.
#[derive(Default)]
pub(super) struct NetworkSectionState {
    inputs: Option<NetworkInputs>,
    pac_mode: bool,
    pac_invalid: bool,
    dirty: NetworkDirty,
    mixed_port_error: Option<String>,
    sysproxy_guard_interval_error: Option<String>,
    network_apply_error: Option<String>,
    network_saving: bool,
    tun_mtu_error: Option<String>,
    tun_apply_error: Option<String>,
    tun_saving: bool,
    service_checking: bool,
    service_installing: bool,
    service_uninstalling: bool,
    service_mode_toggling: bool,
    synced_revision: Revision,
    synced_locale: String,
}

impl NetworkSectionState {
    pub(super) const fn draft_status(&self) -> super::edits::DraftStatus {
        super::edits::DraftStatus {
            dirty: self.dirty.any(),
            saving: self.network_saving || self.tun_saving,
        }
    }

    fn is_service_busy(&self) -> bool {
        self.service_checking
            || self.service_installing
            || self.service_uninstalling
            || self.service_mode_toggling
    }

    pub(super) fn clear_dirty(&mut self) {
        self.dirty = NetworkDirty::default();
    }

    fn ensure_inputs(
        &mut self,
        settings: &SettingsSlice,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> &NetworkInputs {
        let syncable = &settings.syncable;
        let local = &settings.local;
        let current_locale = rust_i18n::locale().to_string();

        if self.inputs.is_none() {
            self.pac_mode = local.system_proxy_pac_url.is_some();
            let pac = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(
                        local
                            .system_proxy_pac_url
                            .as_ref()
                            .map_or("", |url| url.as_str())
                            .to_owned(),
                    )
                    .placeholder("https://example.com/proxy.pac")
            });
            let mixed_port = cx.new(|cx| {
                NumberInputState::new(window, cx)
                    .bounds(1.0, 65535.0)
                    .step(1.0)
                    .precision(0)
                    .default_value(f64::from(syncable.mixed_port), window, cx)
            });
            let sysproxy_guard_interval = cx.new(|cx| {
                NumberInputState::new(window, cx)
                    .bounds(
                        MIN_SYSPROXY_GUARD_INTERVAL_SECS as f64,
                        MAX_SYSPROXY_GUARD_INTERVAL_SECS as f64,
                    )
                    .step(1.0)
                    .precision(0)
                    .default_value(syncable.sysproxy_guard_interval_secs as f64, window, cx)
            });
            let bypass = cx.new(|cx| {
                TextAreaState::new(window, cx)
                    .auto_grow(2, 4)
                    .default_value(format_list_entries(&syncable.system_proxy_bypass))
                    .placeholder(rust_i18n::t!("settings.network.bypass_placeholder").into_owned())
            });
            let tun_mtu = cx.new(|cx| {
                NumberInputState::new(window, cx)
                    .bounds(f64::from(MIN_TUN_MTU), 65535.0)
                    .step(1.0)
                    .precision(0)
                    .default_value(f64::from(syncable.tun.mtu), window, cx)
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
            let tun_exclude_interface = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(format_list_entries(&syncable.tun.exclude_interface))
                    .placeholder(
                        rust_i18n::t!("settings.tun.exclude_interface_placeholder").into_owned(),
                    )
            });
            let tun_include_interface = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(format_list_entries(&syncable.tun.include_interface))
                    .placeholder(
                        rust_i18n::t!("settings.tun.include_interface_placeholder").into_owned(),
                    )
            });
            let tun_interface = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(local.tun_interface_name.clone().unwrap_or_default())
                    .placeholder(rust_i18n::t!("settings.machine.tun_auto").into_owned())
            });

            let subs = vec![
                on_text_change(cx, &pac, |this| {
                    this.network.dirty.pac = true;
                    this.network.pac_invalid = false;
                }),
                on_number_change(cx, &mixed_port, |this| {
                    this.network.dirty.mixed_port = true;
                    this.network.mixed_port_error = None;
                }),
                on_number_change(cx, &sysproxy_guard_interval, |this| {
                    this.network.dirty.sysproxy_guard_interval = true;
                    this.network.sysproxy_guard_interval_error = None;
                }),
                on_text_change(cx, &bypass, |this| {
                    this.network.dirty.bypass = true;
                }),
                on_number_change(cx, &tun_mtu, |this| {
                    this.network.dirty.tun_mtu = true;
                    this.network.tun_mtu_error = None;
                }),
                on_text_change(cx, &tun_dns_hijack, |this| {
                    this.network.dirty.tun_dns_hijack = true;
                }),
                on_text_change(cx, &tun_exclude_routes, |this| {
                    this.network.dirty.tun_exclude_routes = true;
                }),
                on_text_change(cx, &tun_exclude_interface, |this| {
                    this.network.dirty.tun_exclude_interface = true;
                }),
                on_text_change(cx, &tun_include_interface, |this| {
                    this.network.dirty.tun_include_interface = true;
                }),
                on_text_change(cx, &tun_interface, |this| {
                    this.network.dirty.tun_interface = true;
                }),
            ];

            self.synced_revision = settings.revision;
            self.synced_locale = current_locale;
            return self.inputs.insert(NetworkInputs {
                pac,
                mixed_port,
                sysproxy_guard_interval,
                bypass,
                tun_mtu,
                tun_dns_hijack,
                tun_exclude_routes,
                tun_exclude_interface,
                tun_include_interface,
                tun_interface,
                _subs: subs,
            });
        }

        let inputs = self.inputs.as_ref().unwrap();
        if settings.revision != self.synced_revision {
            if !self.dirty.pac {
                self.pac_mode = local.system_proxy_pac_url.is_some();
            }
            sync_single_input(
                &inputs.pac,
                self.dirty.pac,
                local
                    .system_proxy_pac_url
                    .as_ref()
                    .map_or("", |url| url.as_str()),
                window,
                cx,
            );
            sync_number_input(
                &inputs.mixed_port,
                self.dirty.mixed_port,
                &syncable.mixed_port.to_string(),
                window,
                cx,
            );
            sync_number_input(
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
            sync_number_input(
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
                &inputs.tun_exclude_interface,
                self.dirty.tun_exclude_interface,
                &format_list_entries(&syncable.tun.exclude_interface),
                window,
                cx,
            );
            sync_single_input(
                &inputs.tun_include_interface,
                self.dirty.tun_include_interface,
                &format_list_entries(&syncable.tun.include_interface),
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
            inputs.bypass.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.network.bypass_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.tun_dns_hijack.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.tun.dns_hijack_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.tun_exclude_routes.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.tun.exclude_routes_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.tun_exclude_interface.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.tun.exclude_interface_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.tun_include_interface.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.tun.include_interface_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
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

impl SettingsView {
    /// Returns `true` while a privileged service lifecycle action or mode switch is in flight.
    #[must_use]
    pub fn is_service_busy(&self) -> bool {
        self.network.is_service_busy()
    }

    /// Reverts unsaved Network & TUN drafts back to persisted settings and clears dirty flags.
    pub fn discard_network_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.network.clear_dirty();
        self.network.pac_invalid = false;
        self.network.mixed_port_error = None;
        self.network.sysproxy_guard_interval_error = None;
        self.network.network_apply_error = None;
        self.network.tun_mtu_error = None;
        self.network.tun_apply_error = None;
        let settings = self.store.read(cx).settings().clone();
        let syncable = &settings.syncable;
        let local = &settings.local;
        if let Some(inputs) = self.network.inputs.as_ref() {
            self.network.pac_mode = local.system_proxy_pac_url.is_some();
            reset_single_input(
                &inputs.pac,
                local
                    .system_proxy_pac_url
                    .as_ref()
                    .map_or("", |url| url.as_str()),
                window,
                cx,
            );
            reset_number_input(
                &inputs.mixed_port,
                &syncable.mixed_port.to_string(),
                window,
                cx,
            );
            reset_number_input(
                &inputs.sysproxy_guard_interval,
                &syncable.sysproxy_guard_interval_secs.to_string(),
                window,
                cx,
            );
            reset_multiline_input(
                &inputs.bypass,
                &format_list_entries(&syncable.system_proxy_bypass),
                window,
                cx,
            );
            reset_number_input(&inputs.tun_mtu, &syncable.tun.mtu.to_string(), window, cx);
            reset_single_input(
                &inputs.tun_dns_hijack,
                &format_list_entries(&syncable.tun.dns_hijack),
                window,
                cx,
            );
            reset_single_input(
                &inputs.tun_exclude_routes,
                &format_list_entries(&syncable.tun.route_exclude_address),
                window,
                cx,
            );
            reset_single_input(
                &inputs.tun_exclude_interface,
                &format_list_entries(&syncable.tun.exclude_interface),
                window,
                cx,
            );
            reset_single_input(
                &inputs.tun_include_interface,
                &format_list_entries(&syncable.tun.include_interface),
                window,
                cx,
            );
            reset_single_input(
                &inputs.tun_interface,
                local.tun_interface_name.as_deref().unwrap_or(""),
                window,
                cx,
            );
        }
        cx.notify();
    }

    pub(super) fn save_dirty_network_forms(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut ok = true;
        if self.network.dirty.any_inbound() {
            ok &= self.apply_network_form(window, cx);
        }
        if self.network.dirty.any_tun() {
            ok &= self.apply_tun_form(window, cx);
        }
        ok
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
            .w_full()
            .flex()
            .flex_col()
            .gap(px(24.0))
            .child(self.render_inbound_card(&settings, cx))
            .child(self.render_tun_card(&settings, cx))
            .child(self.render_service_card(&settings, cx))
    }
}
