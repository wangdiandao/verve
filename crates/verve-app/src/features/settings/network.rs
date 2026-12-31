//! Network & Takeover settings category: scoped form state, inbound proxy listener,
//! system proxy bypass, TUN core configuration, and privileged `verve-service` supervision.

use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    Styled, Subscription, Window, div, px,
};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt as _;
use gpui_material::theme::{ColorRole, LogicalEdges};
use gpui_material::{
    Button, ControlSize, ListSection, NumberInputEvent, NumberInputState, SemanticTone, Switch,
    Text, TextAreaState, TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{
    MAX_SYSPROXY_GUARD_INTERVAL_SECS, MIN_SYSPROXY_GUARD_INTERVAL_SECS, MIN_TUN_MTU, TunConfig,
};
use verve_core::{
    Revision, RuntimeSlice, ServiceBusyAction, ServiceControlAction, ServiceDriftReason,
    ServiceErrorKind, ServiceStatus, SettingsSlice,
};
use verve_ui_kit::{
    KernelHealthState, ModeButtonGroup, ModeOption, TonalPill, TonalPillTone,
    editorial_collapsible, theme_tokens,
};

use super::validators::{
    format_list_entries, normalize_optional_text, normalize_tun_stack, parse_list_entries,
    reset_multiline_input, reset_number_input, reset_single_input, sync_multiline_input,
    sync_number_input, sync_single_input, validate_mixed_port,
    validate_sysproxy_guard_interval_secs, validate_tun_mtu,
};
use super::{
    SettingsView, editorial_collapsible_colors, editorial_list_section, editorial_multiline_field,
    editorial_number_input, editorial_text_field, setting_content_item, setting_control_item,
    setting_switch_tile, tonal_banner, validation_error_pill,
};
use crate::shell::ConfirmDialogSpec;
use crate::shell::nav::symbol_icon;

#[derive(Debug, Default)]
pub(super) struct NetworkDirty {
    pub(super) pac: bool,
    pub(super) mixed_port: bool,
    pub(super) sysproxy_guard_interval: bool,
    pub(super) bypass: bool,
    pub(super) tun_mtu: bool,
    pub(super) tun_dns_hijack: bool,
    pub(super) tun_exclude_routes: bool,
    pub(super) tun_exclude_interface: bool,
    pub(super) tun_include_interface: bool,
    pub(super) tun_interface: bool,
}

impl NetworkDirty {
    pub(super) const fn any_inbound(&self) -> bool {
        self.pac || self.mixed_port || self.sysproxy_guard_interval || self.bypass
    }

    pub(super) const fn any_tun(&self) -> bool {
        self.tun_mtu
            || self.tun_dns_hijack
            || self.tun_exclude_routes
            || self.tun_exclude_interface
            || self.tun_include_interface
            || self.tun_interface
    }

    pub(super) const fn any(&self) -> bool {
        self.any_inbound() || self.any_tun()
    }
}

pub(super) struct NetworkInputs {
    pac: Entity<TextFieldState>,
    pub(super) mixed_port: Entity<NumberInputState>,
    pub(super) sysproxy_guard_interval: Entity<NumberInputState>,
    pub(super) bypass: Entity<TextAreaState>,
    pub(super) tun_mtu: Entity<NumberInputState>,
    pub(super) tun_dns_hijack: Entity<TextFieldState>,
    pub(super) tun_exclude_routes: Entity<TextFieldState>,
    pub(super) tun_exclude_interface: Entity<TextFieldState>,
    pub(super) tun_include_interface: Entity<TextFieldState>,
    pub(super) tun_interface: Entity<TextFieldState>,
    _subs: Vec<Subscription>,
}

/// Scoped form state for the Network & Takeover settings category.
#[derive(Default)]
pub(super) struct NetworkSectionState {
    inputs: Option<NetworkInputs>,
    pac_mode: bool,
    pac_invalid: bool,
    pub(super) dirty: NetworkDirty,
    pub(super) mixed_port_error: Option<String>,
    pub(super) sysproxy_guard_interval_error: Option<String>,
    pub(super) network_apply_error: Option<String>,
    pub(super) network_saving: bool,
    pub(super) tun_mtu_error: Option<String>,
    pub(super) tun_apply_error: Option<String>,
    pub(super) tun_saving: bool,
    pub(super) service_checking: bool,
    pub(super) service_installing: bool,
    pub(super) service_uninstalling: bool,
    pub(super) service_mode_toggling: bool,
    synced_revision: Revision,
    synced_locale: String,
}

impl NetworkSectionState {
    pub(super) fn is_service_busy(&self) -> bool {
        self.service_checking
            || self.service_installing
            || self.service_uninstalling
            || self.service_mode_toggling
    }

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
                cx.subscribe(&pac, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.network.dirty.pac = true;
                        this.network.pac_invalid = false;
                        cx.notify();
                    }
                }),
                cx.subscribe(&mixed_port, |this, _, ev: &NumberInputEvent, cx| {
                    if matches!(ev, NumberInputEvent::Change(_)) {
                        this.network.dirty.mixed_port = true;
                        this.network.mixed_port_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &sysproxy_guard_interval,
                    |this, _, ev: &NumberInputEvent, cx| {
                        if matches!(ev, NumberInputEvent::Change(_)) {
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
                cx.subscribe(&tun_mtu, |this, _, ev: &NumberInputEvent, cx| {
                    if matches!(ev, NumberInputEvent::Change(_)) {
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
                cx.subscribe(
                    &tun_exclude_interface,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.network.dirty.tun_exclude_interface = true;
                            cx.notify();
                        }
                    },
                ),
                cx.subscribe(
                    &tun_include_interface,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.network.dirty.tun_include_interface = true;
                            cx.notify();
                        }
                    },
                ),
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

/// Resolves the [`KernelHealthState`] and localized pill label for a [`ServiceStatus`].
pub(super) fn service_status_badge(
    status: &ServiceStatus,
    service_mode_enabled: bool,
    service_needs_repair: bool,
) -> (KernelHealthState, String) {
    if service_needs_repair {
        return (
            KernelHealthState::Fault,
            rust_i18n::t!("settings.service.status_needs_repair").into_owned(),
        );
    }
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

fn mismatched_service_version<'a>(
    service_version: Option<&'a str>,
    app_version: &str,
) -> Option<&'a str> {
    service_version
        .map(str::trim)
        .filter(|v| !v.is_empty() && *v != app_version)
}

fn service_repair_detail(runtime: &RuntimeSlice) -> String {
    if let Some(reason) = runtime.service_drift_reason {
        if reason == ServiceDriftReason::VersionMismatch {
            let app_version = env!("CARGO_PKG_VERSION");
            if let Some(service_version) =
                mismatched_service_version(runtime.service_version.as_deref(), app_version)
            {
                let service_ver = service_version.trim_start_matches(['v', 'V']);
                let app_ver = app_version.trim_start_matches(['v', 'V']);
                return rust_i18n::t!(
                    "settings.service.repair_reason_version_mismatch",
                    service_version = service_ver,
                    app_version = app_ver,
                )
                .into_owned();
            }
        }
        return crate::i18n::localize_service_drift_reason(reason);
    }
    if runtime.service_error_kind == Some(ServiceErrorKind::Unauthorized) {
        return rust_i18n::t!("settings.service.repair_reason_auth").into_owned();
    }
    if let ServiceStatus::Unavailable { reason: Some(msg) } = &runtime.service_status {
        let trimmed = msg.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    match runtime.service_error_kind {
        Some(ServiceErrorKind::UnsupportedVersion) => {
            let app_version = env!("CARGO_PKG_VERSION");
            if let Some(service_version) =
                mismatched_service_version(runtime.service_version.as_deref(), app_version)
            {
                let service_ver = service_version.trim_start_matches(['v', 'V']);
                let app_ver = app_version.trim_start_matches(['v', 'V']);
                rust_i18n::t!(
                    "settings.service.repair_reason_version_mismatch",
                    service_version = service_ver,
                    app_version = app_ver,
                )
                .into_owned()
            } else {
                rust_i18n::t!("settings.service.repair_reason_version").into_owned()
            }
        }
        Some(ServiceErrorKind::UntrustedBinary) => {
            rust_i18n::t!("settings.service.repair_reason_binary").into_owned()
        }
        Some(ServiceErrorKind::Unauthorized) => {
            rust_i18n::t!("settings.service.repair_reason_auth").into_owned()
        }
        _ => rust_i18n::t!("settings.service.repair_reason_generic").into_owned(),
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

    /// Toggles privileged service mode with an in-flight guard and truthful error reporting.
    pub fn trigger_set_service_mode(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.network.is_service_busy() {
            return false;
        }
        self.network.service_mode_toggling = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_set_service_mode(enabled).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.network.service_mode_toggling = false;
                        if let Err(err) = res {
                            this.commands.notify_core_error(&err);
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Probes `verve-service` status asynchronously with an in-flight guard.
    pub fn trigger_service_check(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.network.is_service_busy() {
            return false;
        }
        self.network.service_checking = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_service_action(ServiceControlAction::CheckStatus)
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.network.service_checking = false;
                        match res {
                            Ok(_) => {
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.service.status_checked_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.commands.notify_core_error(&err);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Installs or repairs `verve-service` asynchronously with an in-flight guard.
    pub fn trigger_service_install(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.network.is_service_busy() {
            return false;
        }
        let was_repair = self.store.read(cx).runtime().service_needs_repair;
        self.network.service_installing = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_service_action(ServiceControlAction::Install)
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.network.service_installing = false;
                        match res {
                            Ok(_) => {
                                let toast_key = if was_repair {
                                    "settings.service.repaired_toast"
                                } else {
                                    "settings.service.installed_toast"
                                };
                                this.commands
                                    .notify_info(rust_i18n::t!(toast_key).into_owned());
                            }
                            Err(err) => {
                                this.commands.notify_core_error(&err);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Uninstalls `verve-service` asynchronously with an in-flight guard.
    pub fn trigger_service_uninstall(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.network.is_service_busy() {
            return false;
        }
        self.network.service_uninstalling = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_service_action(ServiceControlAction::Uninstall)
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.network.service_uninstalling = false;
                        match res {
                            Ok(_) => {
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.service.uninstalled_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.commands.notify_core_error(&err);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Opens the destructive confirmation dialog before uninstalling `verve-service`.
    pub fn request_service_uninstall(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.network.is_service_busy() {
            return;
        }
        let weak = cx.weak_entity();
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!("settings.service.uninstall_confirm_title").into_owned(),
            rust_i18n::t!("settings.service.uninstall_confirm_desc").into_owned(),
            rust_i18n::t!("settings.service.uninstall").into_owned(),
            move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.trigger_service_uninstall(window, cx);
                });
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
            .w_full()
            .flex()
            .flex_col()
            .gap(px(24.0))
            .child(self.render_inbound_card(&settings, cx))
            .child(self.render_tun_card(&settings, cx))
            .child(self.render_service_card(&settings, cx))
    }

    fn render_inbound_card(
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
                                .child(self.target(super::Field::MixedPort, port_field)),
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
                                .child(self.target(super::Field::GuardInterval, interval_field)),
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
        .trailing(self.target(super::Field::Guard, guard_switch))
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
            .child(self.target(super::Field::Bypass, bypass_field));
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
            .item(self.target_switch(super::Field::AllowLan, allow_lan_row))
            .item(self.target_switch(super::Field::Ipv6, ipv6_row));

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
                self.target(super::Field::ProxyTarget, selector),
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
                .item(self.target_switch(super::Field::DefaultBypass, default_bypass_row))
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
                self.target(super::Field::Uwp, check),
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

    fn render_tun_card(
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
                        .child(self.target(super::Field::Mtu, mtu_field)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.0))
                        .child(self.target(super::Field::TunInterface, interface_field)),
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
                        .child(self.target(super::Field::DnsHijack, dns_hijack_field)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.0))
                        .child(self.target(super::Field::ExcludeRoutes, exclude_routes_field)),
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
        let interfaces_row =
            setting_content_item(
                "settings-tun-interfaces-row",
                rust_i18n::t!("settings.tun.exclude_interface_label").into_owned(),
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(12.0))
                    .child(div().flex_1().min_w(px(220.0)).child(
                        self.target(super::Field::ExcludeInterface, exclude_interface_field),
                    ))
                    .child(div().flex_1().min_w(px(220.0)).child(
                        self.target(super::Field::IncludeInterface, include_interface_field),
                    )),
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
                self.target(super::Field::Stack, stack_selector),
                &tokens,
            ))
            .item(self.target_switch(super::Field::AutoRoute, auto_route_row))
            .item(self.target_switch(super::Field::StrictRoute, strict_route_row))
            .item(self.target_switch(super::Field::AutoDisableProxy, auto_disable_row))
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

    fn render_service_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let local = &settings.local;
        let runtime = self.store.read(cx).runtime().clone();
        let service_status = &runtime.service_status;
        let needs_repair = runtime.service_needs_repair;
        let service_busy = self.network.is_service_busy() || runtime.service_busy.is_some();

        let (health_state, health_label) =
            service_status_badge(service_status, local.service_mode_enabled, needs_repair);
        let status_tone = match health_state {
            KernelHealthState::Running => TonalPillTone::Success,
            KernelHealthState::Starting => TonalPillTone::Warning,
            KernelHealthState::Fault => TonalPillTone::Error,
            KernelHealthState::Stopped => TonalPillTone::Neutral,
        };
        let status_pill = TonalPill::new(health_label)
            .tone(status_tone)
            .leading_dot(true)
            .into_any_element();

        let unavailable_reason = match service_status {
            ServiceStatus::Unavailable { reason: Some(msg) } if !msg.trim().is_empty() => {
                Some(msg.clone())
            }
            _ => None,
        };

        let mode_view = cx.weak_entity();
        let service_mode_row = setting_switch_tile(
            "settings-service-mode",
            rust_i18n::t!("settings.machine.service_mode").into_owned(),
            local.service_mode_enabled,
            service_busy,
            &tokens,
            move |enabled, window, cx| {
                let _ = mode_view.update(cx, |this, cx| {
                    this.trigger_set_service_mode(enabled, window, cx);
                });
            },
        );

        let check_view = cx.weak_entity();
        let check_busy = self.network.service_checking
            || matches!(runtime.service_busy, Some(ServiceBusyAction::Checking));
        let check_btn = Button::tonal(
            "settings-service-check",
            rust_i18n::t!("settings.service.check_status").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::REFRESH))
        .loading(check_busy)
        .disabled(service_busy && !check_busy)
        .on_activate(move |window, cx| {
            let _ = check_view.update(cx, |this, cx| {
                this.trigger_service_check(window, cx);
            });
        });

        let install_view = cx.weak_entity();
        let install_label = if needs_repair {
            rust_i18n::t!("settings.service.repair").into_owned()
        } else {
            rust_i18n::t!("settings.service.install").into_owned()
        };
        let install_busy = self.network.service_installing
            || matches!(runtime.service_busy, Some(ServiceBusyAction::Installing));
        let install_icon = if needs_repair {
            symbol_icon(Symbol::BUILD)
        } else {
            symbol_icon(Symbol::DOWNLOAD)
        };
        let install_btn = if needs_repair {
            Button::filled("settings-service-install", install_label).tone(SemanticTone::Danger)
        } else {
            Button::filled("settings-service-install", install_label)
        }
        .size(ControlSize::Small)
        .leading_icon(install_icon)
        .loading(install_busy)
        .disabled(service_busy && !install_busy)
        .on_activate(move |window, cx| {
            let _ = install_view.update(cx, |this, cx| {
                this.trigger_service_install(window, cx);
            });
        });

        let uninstall_view = cx.weak_entity();
        let uninstall_busy = self.network.service_uninstalling
            || matches!(runtime.service_busy, Some(ServiceBusyAction::Uninstalling));
        let uninstall_btn = Button::tonal(
            "settings-service-uninstall",
            rust_i18n::t!("settings.service.uninstall").into_owned(),
        )
        .size(ControlSize::Small)
        .tone(SemanticTone::Danger)
        .leading_icon(symbol_icon(Symbol::DELETE))
        .loading(uninstall_busy)
        .disabled(service_busy && !uninstall_busy)
        .on_activate(move |window, cx| {
            let _ = uninstall_view.update(cx, |this, cx| {
                this.request_service_uninstall(window, cx);
            });
        });

        let mut section = ListSection::segmented("settings-service-list")
            .item(self.target_switch(super::Field::ServiceMode, service_mode_row));

        let mismatched_version = mismatched_service_version(
            runtime.service_version.as_deref(),
            env!("CARGO_PKG_VERSION"),
        );
        if mismatched_version.is_some()
            || runtime.service_restart_count > 0
            || runtime.service_supports_staging
        {
            let mut pills = div()
                .id("settings-service-metadata")
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0));
            if let Some(version) = mismatched_version {
                let version_pill = div().id("settings-service-version-pill").child(
                    TonalPill::new(format!(
                        "{} {version}",
                        rust_i18n::t!("settings.service.version_label")
                    ))
                    .tone(TonalPillTone::Error),
                );
                #[cfg(any(test, feature = "test-support"))]
                let version_pill = version_pill.test_support();
                pills = pills.child(version_pill);
            }
            if runtime.service_supports_staging {
                pills = pills.child(
                    TonalPill::new(
                        rust_i18n::t!("settings.service.staging_supported").into_owned(),
                    )
                    .tone(TonalPillTone::Secondary),
                );
            }
            if runtime.service_restart_count > 0 {
                pills = pills.child(
                    TonalPill::new(format!(
                        "{} {}",
                        rust_i18n::t!("settings.service.restarts_label"),
                        runtime.service_restart_count
                    ))
                    .tone(TonalPillTone::Warning),
                );
            }
            section = section.item(setting_content_item(
                "settings-service-metadata-row",
                rust_i18n::t!("settings.service.title").into_owned(),
                pills,
                &tokens,
            ));
        }

        if needs_repair {
            section = section.item(setting_content_item(
                "settings-service-repair-row",
                rust_i18n::t!("settings.service.repair_banner_title").into_owned(),
                tonal_banner(
                    "settings-service-repair-banner",
                    service_repair_detail(&runtime),
                    SemanticTone::Danger,
                )
                .title(rust_i18n::t!("settings.service.repair_banner_title").into_owned())
                .icon(symbol_icon(Symbol::BUILD)),
                &tokens,
            ));
        } else if let Some(reason) = unavailable_reason {
            section = section.item(setting_content_item(
                "settings-service-unavailable-row",
                rust_i18n::t!("settings.service.unavailable_reason_title").into_owned(),
                tonal_banner(
                    "settings-service-unavailable-detail",
                    reason,
                    SemanticTone::Warning,
                )
                .title(rust_i18n::t!("settings.service.unavailable_reason_title").into_owned())
                .icon(symbol_icon(Symbol::SHIELD)),
                &tokens,
            ));
        }

        if let Some(exit_reason) = self.visible_service_last_exit_reason(&runtime) {
            let dismiss_view = cx.weak_entity();
            section = section.item(setting_content_item(
                "settings-service-last-exit-row",
                rust_i18n::t!("settings.service.last_exit_reason_title").into_owned(),
                tonal_banner(
                    "settings-service-last-exit-reason",
                    exit_reason,
                    SemanticTone::Warning,
                )
                .title(rust_i18n::t!("settings.service.last_exit_reason_title").into_owned())
                .icon(symbol_icon(Symbol::WARNING))
                .dismiss_label(rust_i18n::t!("settings.service.dismiss_last_exit").into_owned())
                .on_dismiss(move |_, cx| {
                    let _ = dismiss_view.update(cx, |this, cx| {
                        this.dismiss_service_last_exit_reason(cx);
                    });
                }),
                &tokens,
            ));
        }

        section = section.item(setting_content_item(
            "settings-service-actions-row",
            rust_i18n::t!("settings.service.title").into_owned(),
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(check_btn)
                .child(install_btn)
                .child(uninstall_btn),
            &tokens,
        ));

        editorial_list_section(
            rust_i18n::t!("settings.service.title").into_owned(),
            Some(status_pill),
            section,
        )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_service_status_variants_to_health_states() {
        let (state, _) = service_status_badge(&ServiceStatus::Unknown, false, false);
        assert_eq!(state, KernelHealthState::Stopped);

        let (state, _) = service_status_badge(
            &ServiceStatus::Available {
                running_pid: Some(4242),
            },
            true,
            false,
        );
        assert_eq!(state, KernelHealthState::Running);

        let (state, _) = service_status_badge(
            &ServiceStatus::Available { running_pid: None },
            false,
            false,
        );
        assert_eq!(state, KernelHealthState::Running);

        let (state, _) = service_status_badge(
            &ServiceStatus::Unavailable {
                reason: Some("pipe not found".into()),
            },
            true,
            false,
        );
        assert_eq!(state, KernelHealthState::Fault);

        let (state, _) = service_status_badge(
            &ServiceStatus::Unavailable {
                reason: Some("pipe not found".into()),
            },
            false,
            false,
        );
        assert_eq!(state, KernelHealthState::Stopped);

        let (state, _) = service_status_badge(
            &ServiceStatus::Unavailable {
                reason: Some("protocol version mismatch".into()),
            },
            false,
            true,
        );
        assert_eq!(state, KernelHealthState::Fault);
    }

    #[test]
    fn hides_matching_service_version_and_surfaces_mismatch() {
        assert_eq!(mismatched_service_version(None, "0.5.1"), None);
        assert_eq!(mismatched_service_version(Some(""), "0.5.1"), None);
        assert_eq!(mismatched_service_version(Some("   "), "0.5.1"), None);
        assert_eq!(mismatched_service_version(Some("0.5.1"), "0.5.1"), None);
        assert_eq!(mismatched_service_version(Some(" 0.5.1 "), "0.5.1"), None);
        assert_eq!(
            mismatched_service_version(Some("0.5.0"), "0.5.1"),
            Some("0.5.0")
        );
    }

    #[test]
    fn service_repair_detail_includes_versions_on_mismatch() {
        let mut runtime = RuntimeSlice {
            service_status: ServiceStatus::Available {
                running_pid: Some(1234),
            },
            service_version: Some("0.4.9".into()),
            service_needs_repair: true,
            service_error_kind: Some(ServiceErrorKind::UnsupportedVersion),
            ..Default::default()
        };

        let detail = service_repair_detail(&runtime);
        let expected_app_ver = format!("v{}", env!("CARGO_PKG_VERSION"));
        assert!(
            detail.contains("v0.4.9") && detail.contains(&expected_app_ver),
            "expected repair detail to contain both mismatched versions, got: {detail}"
        );

        runtime.service_version = None;
        let fallback = service_repair_detail(&runtime);
        assert!(
            !fallback.contains("%{") && !fallback.is_empty(),
            "expected clean fallback repair detail without unresolved placeholders, got: {fallback}"
        );

        let auth_denied = RuntimeSlice {
            service_status: ServiceStatus::Unavailable {
                reason: Some("kernel I/O error: Access is denied. (os error 5)".into()),
            },
            service_needs_repair: true,
            service_error_kind: Some(ServiceErrorKind::Unauthorized),
            ..Default::default()
        };
        let auth_detail = service_repair_detail(&auth_denied);
        assert!(
            !auth_detail.contains("os error 5") && !auth_detail.is_empty(),
            "expected localized auth repair guidance instead of raw OS error, got: {auth_detail}"
        );

        // Verify all 5 typed ServiceDriftReason variants render non-empty distinct guidance.
        let mut seen = std::collections::HashSet::new();
        for reason in [
            ServiceDriftReason::VersionMismatch,
            ServiceDriftReason::BinaryOutsideTrustedDirs,
            ServiceDriftReason::UnpinnedUserWritableBinary,
            ServiceDriftReason::KernelDigestChanged,
            ServiceDriftReason::OwnerSidMismatch,
        ] {
            let drifted = RuntimeSlice {
                service_status: ServiceStatus::Available { running_pid: None },
                service_needs_repair: true,
                service_drift_reason: Some(reason),
                ..Default::default()
            };
            let msg = service_repair_detail(&drifted);
            assert!(
                !msg.is_empty() && !msg.contains("%{"),
                "unexpected drift detail for {reason:?}: {msg}"
            );
            assert!(
                seen.insert(msg.clone()),
                "drift detail for {reason:?} should be distinct: {msg}"
            );
        }
    }
}
