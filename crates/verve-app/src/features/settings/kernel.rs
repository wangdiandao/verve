//! Kernel & Overrides settings category: scoped form state, log level, unified delay,
//! progressive-disclosure DNS override (collapsed when disabled), GeoData & runtime actions,
//! and collapsed-by-default External TCP Controller.

mod panel;

use std::path::{Path, PathBuf};

use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    Styled, Subscription, Window, div, prelude::FluentBuilder, px,
};
use gpui_material::theme::{ColorRole, LogicalEdges};
use gpui_material::{
    Button, ChoiceOption, ControlSize, ListSection, NumberInputEvent, NumberInputState,
    SemanticTone, Switch, Text, TextAreaState, TextFieldEvent, TextFieldState, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{
    DEFAULT_DELAY_TEST_TIMEOUT_MS, DEFAULT_DELAY_TEST_URL, DnsConfig, ExternalControllerConfig,
    MAX_DELAY_TEST_TIMEOUT_MS, MIN_DELAY_TEST_TIMEOUT_MS,
};
use verve_core::{
    GeoDataState, KernelTransitionState, MihomoBinaryResolution, Revision, SettingsSlice,
};
use verve_ui_kit::{
    EditorialHeader, ModeButtonGroup, ModeOption, TonalPill, TonalPillTone, editorial_collapsible,
    theme_tokens,
};

use super::dns_query_sheet::DnsQuerySheet;
use super::dns_sheet::{ActiveRuntimePreviewSheet, DnsYamlEditorSheet};
use super::validators::{
    format_hosts_entries, format_list_entries, generate_controller_secret, parse_hosts_entries,
    parse_list_entries, reset_multiline_input, reset_number_input, reset_single_input,
    sync_multiline_input, sync_number_input, sync_single_input, validate_delay_timeout_ms,
    validate_http_url,
};
use super::{
    SettingsView, editorial_collapsible_colors, editorial_list_section, editorial_multiline_field,
    editorial_number_input, editorial_secure_field, editorial_text_field, setting_choice_tile,
    setting_content_item, setting_control_item, setting_switch_tile, tonal_banner,
    validation_error_pill,
};
use crate::shell::SideSheetSpec;
use crate::shell::nav::symbol_icon;

#[derive(Debug, Default)]
pub(super) struct KernelDirty {
    pub(super) mihomo_binary_path: bool,
    pub(super) delay_test_url: bool,
    pub(super) delay_test_timeout_ms: bool,
    pub(super) dns_fake_ip_range: bool,
    pub(super) dns_fake_ip_filter: bool,
    pub(super) dns_default_nameserver: bool,
    pub(super) dns_nameserver: bool,
    pub(super) dns_direct_nameserver: bool,
    pub(super) dns_fallback: bool,
    pub(super) dns_hosts: bool,
    pub(super) ext_ctrl_enabled: bool,
    pub(super) ext_ctrl_listen_addr: bool,
    pub(super) ext_ctrl_secret: bool,
    pub(super) ext_ctrl_cors_origins: bool,
    pub(super) ext_ctrl_cors_private_network: bool,
}

impl KernelDirty {
    pub(super) const fn any_behavior(&self) -> bool {
        self.delay_test_url || self.delay_test_timeout_ms
    }

    pub(super) const fn any_dns(&self) -> bool {
        self.dns_fake_ip_range
            || self.dns_fake_ip_filter
            || self.dns_default_nameserver
            || self.dns_nameserver
            || self.dns_direct_nameserver
            || self.dns_fallback
            || self.dns_hosts
    }

    pub(super) const fn any_ext_ctrl(&self) -> bool {
        self.ext_ctrl_enabled
            || self.ext_ctrl_listen_addr
            || self.ext_ctrl_secret
            || self.ext_ctrl_cors_origins
            || self.ext_ctrl_cors_private_network
    }

    pub(super) const fn any(&self) -> bool {
        self.mihomo_binary_path || self.any_behavior() || self.any_dns() || self.any_ext_ctrl()
    }
}

pub(super) struct KernelInputs {
    pub(super) mihomo_binary_path: Entity<TextFieldState>,
    pub(super) delay_test_url: Entity<TextFieldState>,
    pub(super) delay_test_timeout_ms: Entity<NumberInputState>,
    pub(super) dns_fake_ip_range: Entity<TextFieldState>,
    pub(super) dns_fake_ip_filter: Entity<TextFieldState>,
    pub(super) dns_default_nameserver: Entity<TextFieldState>,
    pub(super) dns_nameserver: Entity<TextFieldState>,
    pub(super) dns_direct_nameserver: Entity<TextFieldState>,
    pub(super) dns_fallback: Entity<TextFieldState>,
    pub(super) dns_hosts: Entity<TextAreaState>,
    pub(super) ext_ctrl_listen_addr: Entity<TextFieldState>,
    pub(super) ext_ctrl_secret: Entity<TextFieldState>,
    pub(super) ext_ctrl_cors_origins: Entity<TextFieldState>,
    _subs: Vec<Subscription>,
}

/// Scoped form state for the Kernel & Overrides settings category.
#[derive(Default)]
pub(super) struct KernelSectionState {
    inputs: Option<KernelInputs>,
    pub(super) dirty: KernelDirty,
    pub(super) binary_path_error: Option<String>,
    pub(super) binary_path_saving: bool,
    pub(super) delay_url_error: Option<String>,
    pub(super) delay_timeout_error: Option<String>,
    pub(super) kernel_apply_error: Option<String>,
    pub(super) kernel_saving: bool,
    pub(super) dns_apply_error: Option<String>,
    pub(super) dns_saving: bool,
    pub(super) geodata_updating: bool,
    pub(super) kernel_power_busy: bool,
    pub(super) kernel_restarting: bool,
    pub(super) external_controller_expanded: bool,
    pub(super) ext_ctrl_enabled_draft: bool,
    pub(super) ext_ctrl_cors_private_draft: bool,
    pub(super) ext_ctrl_error: Option<String>,
    pub(super) ext_ctrl_saving: bool,
    synced_revision: Revision,
    synced_locale: String,
}

impl KernelSectionState {
    pub(super) fn is_kernel_lifecycle_busy(&self) -> bool {
        self.kernel_power_busy || self.kernel_restarting
    }

    pub(super) fn new(initial: &ExternalControllerConfig) -> Self {
        Self {
            ext_ctrl_enabled_draft: initial.enabled,
            ext_ctrl_cors_private_draft: initial.cors_allow_private_network,
            ..Default::default()
        }
    }

    pub(super) fn clear_dirty(&mut self) {
        self.dirty = KernelDirty::default();
    }

    pub(super) fn ensure_inputs(
        &mut self,
        settings: &SettingsSlice,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> &KernelInputs {
        let syncable = &settings.syncable;
        let current_locale = rust_i18n::locale().to_string();
        let local_bin_str = settings
            .local
            .mihomo_binary_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        if self.inputs.is_none() {
            let mihomo_binary_path = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(local_bin_str)
                    .placeholder(
                        rust_i18n::t!("settings.kernel.binary_path_placeholder").into_owned(),
                    )
            });
            let delay_test_url = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(syncable.default_delay_test_url.clone())
                    .placeholder(
                        rust_i18n::t!("settings.kernel.delay_url_placeholder").into_owned(),
                    )
            });
            let delay_test_timeout_ms = cx.new(|cx| {
                NumberInputState::new(window, cx)
                    .bounds(
                        MIN_DELAY_TEST_TIMEOUT_MS as f64,
                        MAX_DELAY_TEST_TIMEOUT_MS as f64,
                    )
                    .step(100.0)
                    .precision(0)
                    .default_value(syncable.default_delay_test_timeout_ms as f64, window, cx)
            });
            let dns_fake_ip_range = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(syncable.dns.fake_ip_range.clone())
                    .placeholder(
                        rust_i18n::t!("settings.dns.fake_ip_range_placeholder").into_owned(),
                    )
            });
            let dns_fake_ip_filter = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(format_list_entries(&syncable.dns.fake_ip_filter))
                    .placeholder(
                        rust_i18n::t!("settings.dns.fake_ip_filter_placeholder").into_owned(),
                    )
            });
            let dns_default_nameserver = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(format_list_entries(&syncable.dns.default_nameserver))
                    .placeholder(rust_i18n::t!("settings.dns.default_ns_placeholder").into_owned())
            });
            let dns_nameserver = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(format_list_entries(&syncable.dns.nameserver))
                    .placeholder(rust_i18n::t!("settings.dns.nameserver_placeholder").into_owned())
            });
            let dns_direct_nameserver = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(format_list_entries(&syncable.dns.direct_nameserver))
                    .placeholder(rust_i18n::t!("settings.dns.direct_ns_placeholder").into_owned())
            });
            let dns_fallback = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(format_list_entries(&syncable.dns.fallback))
                    .placeholder(rust_i18n::t!("settings.dns.fallback_placeholder").into_owned())
            });
            let dns_hosts = cx.new(|cx| {
                TextAreaState::new(window, cx)
                    .auto_grow(2, 4)
                    .default_value(format_hosts_entries(&syncable.dns.hosts))
                    .placeholder(rust_i18n::t!("settings.dns.hosts_placeholder").into_owned())
            });
            let ext_ctrl_listen_addr = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(syncable.external_controller.listen_addr.clone())
                    .placeholder(
                        rust_i18n::t!("settings.external_controller.listen_addr_placeholder")
                            .into_owned(),
                    )
            });
            let ext_ctrl_secret = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .masked(true)
                    .default_value(syncable.external_controller.secret.clone())
                    .placeholder(
                        rust_i18n::t!("settings.external_controller.secret_placeholder")
                            .into_owned(),
                    )
            });
            let ext_ctrl_cors_origins = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(format_list_entries(
                        &syncable.external_controller.cors_allow_origins,
                    ))
                    .placeholder(
                        rust_i18n::t!("settings.external_controller.cors_origins_placeholder")
                            .into_owned(),
                    )
            });

            let subs = vec![
                cx.subscribe(&mihomo_binary_path, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.kernel.dirty.mihomo_binary_path = true;
                        this.kernel.binary_path_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(&delay_test_url, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.kernel.dirty.delay_test_url = true;
                        this.kernel.delay_url_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &delay_test_timeout_ms,
                    |this, _, ev: &NumberInputEvent, cx| {
                        if matches!(ev, NumberInputEvent::Change(_)) {
                            this.kernel.dirty.delay_test_timeout_ms = true;
                            this.kernel.delay_timeout_error = None;
                            cx.notify();
                        }
                    },
                ),
                cx.subscribe(&dns_fake_ip_range, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.kernel.dirty.dns_fake_ip_range = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&dns_fake_ip_filter, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.kernel.dirty.dns_fake_ip_filter = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &dns_default_nameserver,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.kernel.dirty.dns_default_nameserver = true;
                            cx.notify();
                        }
                    },
                ),
                cx.subscribe(&dns_nameserver, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.kernel.dirty.dns_nameserver = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &dns_direct_nameserver,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.kernel.dirty.dns_direct_nameserver = true;
                            cx.notify();
                        }
                    },
                ),
                cx.subscribe(&dns_fallback, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.kernel.dirty.dns_fallback = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&dns_hosts, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.kernel.dirty.dns_hosts = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&ext_ctrl_listen_addr, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.kernel.dirty.ext_ctrl_listen_addr = true;
                        this.kernel.ext_ctrl_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(&ext_ctrl_secret, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.kernel.dirty.ext_ctrl_secret = true;
                        this.kernel.ext_ctrl_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &ext_ctrl_cors_origins,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.kernel.dirty.ext_ctrl_cors_origins = true;
                            this.kernel.ext_ctrl_error = None;
                            cx.notify();
                        }
                    },
                ),
            ];

            self.ext_ctrl_enabled_draft = syncable.external_controller.enabled;
            self.ext_ctrl_cors_private_draft =
                syncable.external_controller.cors_allow_private_network;
            self.synced_revision = settings.revision;
            self.synced_locale = current_locale;
            return self.inputs.insert(KernelInputs {
                mihomo_binary_path,
                delay_test_url,
                delay_test_timeout_ms,
                dns_fake_ip_range,
                dns_fake_ip_filter,
                dns_default_nameserver,
                dns_nameserver,
                dns_direct_nameserver,
                dns_fallback,
                dns_hosts,
                ext_ctrl_listen_addr,
                ext_ctrl_secret,
                ext_ctrl_cors_origins,
                _subs: subs,
            });
        }

        let inputs = self.inputs.as_ref().unwrap();
        if settings.revision != self.synced_revision {
            sync_single_input(
                &inputs.mihomo_binary_path,
                self.dirty.mihomo_binary_path,
                &local_bin_str,
                window,
                cx,
            );
            sync_single_input(
                &inputs.delay_test_url,
                self.dirty.delay_test_url,
                &syncable.default_delay_test_url,
                window,
                cx,
            );
            sync_number_input(
                &inputs.delay_test_timeout_ms,
                self.dirty.delay_test_timeout_ms,
                &syncable.default_delay_test_timeout_ms.to_string(),
                window,
                cx,
            );
            sync_single_input(
                &inputs.dns_fake_ip_range,
                self.dirty.dns_fake_ip_range,
                &syncable.dns.fake_ip_range,
                window,
                cx,
            );
            sync_single_input(
                &inputs.dns_fake_ip_filter,
                self.dirty.dns_fake_ip_filter,
                &format_list_entries(&syncable.dns.fake_ip_filter),
                window,
                cx,
            );
            sync_single_input(
                &inputs.dns_default_nameserver,
                self.dirty.dns_default_nameserver,
                &format_list_entries(&syncable.dns.default_nameserver),
                window,
                cx,
            );
            sync_single_input(
                &inputs.dns_nameserver,
                self.dirty.dns_nameserver,
                &format_list_entries(&syncable.dns.nameserver),
                window,
                cx,
            );
            sync_single_input(
                &inputs.dns_direct_nameserver,
                self.dirty.dns_direct_nameserver,
                &format_list_entries(&syncable.dns.direct_nameserver),
                window,
                cx,
            );
            sync_single_input(
                &inputs.dns_fallback,
                self.dirty.dns_fallback,
                &format_list_entries(&syncable.dns.fallback),
                window,
                cx,
            );
            sync_multiline_input(
                &inputs.dns_hosts,
                self.dirty.dns_hosts,
                &format_hosts_entries(&syncable.dns.hosts),
                window,
                cx,
            );
            if !self.dirty.ext_ctrl_enabled {
                self.ext_ctrl_enabled_draft = syncable.external_controller.enabled;
            }
            if !self.dirty.ext_ctrl_cors_private_network {
                self.ext_ctrl_cors_private_draft =
                    syncable.external_controller.cors_allow_private_network;
            }
            sync_single_input(
                &inputs.ext_ctrl_listen_addr,
                self.dirty.ext_ctrl_listen_addr,
                &syncable.external_controller.listen_addr,
                window,
                cx,
            );
            sync_single_input(
                &inputs.ext_ctrl_secret,
                self.dirty.ext_ctrl_secret,
                &syncable.external_controller.secret,
                window,
                cx,
            );
            sync_single_input(
                &inputs.ext_ctrl_cors_origins,
                self.dirty.ext_ctrl_cors_origins,
                &format_list_entries(&syncable.external_controller.cors_allow_origins),
                window,
                cx,
            );
            self.synced_revision = settings.revision;
        }
        if current_locale != self.synced_locale {
            inputs.mihomo_binary_path.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.kernel.binary_path_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.delay_test_url.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.kernel.delay_url_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.dns_fake_ip_range.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.dns.fake_ip_range_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.dns_fake_ip_filter.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.dns.fake_ip_filter_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.dns_default_nameserver.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.dns.default_ns_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.dns_nameserver.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.dns.nameserver_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.dns_direct_nameserver.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.dns.direct_ns_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.dns_fallback.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.dns.fallback_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.dns_hosts.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.dns.hosts_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.ext_ctrl_listen_addr.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.external_controller.listen_addr_placeholder")
                        .into_owned(),
                    window,
                    cx,
                );
            });
            inputs.ext_ctrl_secret.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.external_controller.secret_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.ext_ctrl_cors_origins.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.external_controller.cors_origins_placeholder")
                        .into_owned(),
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
    /// Returns the inline validation/apply error for the custom Mihomo binary path, if any.
    #[must_use]
    pub fn kernel_binary_error(&self) -> Option<&str> {
        self.kernel.binary_path_error.as_deref()
    }

    /// Updates the custom Mihomo binary path draft input programmatically.
    pub fn set_kernel_binary_path_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let field = self
            .kernel
            .ensure_inputs(&settings, window, cx)
            .mihomo_binary_path
            .clone();
        let value = value.into();
        field.update(cx, |state, cx| state.set_value(value, window, cx));
        self.kernel.dirty.mihomo_binary_path = true;
        self.kernel.binary_path_error = None;
        cx.notify();
    }

    /// Validates and persists the custom Mihomo binary path (`None` when empty -> auto-detect).
    pub fn apply_kernel_binary_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.kernel.binary_path_saving {
            return;
        }
        let settings = self.store.read(cx).settings().clone();
        let field = self
            .kernel
            .ensure_inputs(&settings, window, cx)
            .mihomo_binary_path
            .clone();
        let raw = field.read(cx).value();
        let trimmed = raw.trim();
        let target = (!trimmed.is_empty()).then(|| PathBuf::from(trimmed));

        self.kernel.binary_path_error = None;
        self.kernel.binary_path_saving = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_set_mihomo_binary_path(target).await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel.binary_path_saving = false;
                        match res {
                            Ok(()) => {
                                this.kernel.binary_path_error = None;
                                this.kernel.dirty.mihomo_binary_path = false;
                                let saved = this
                                    .store
                                    .read(cx)
                                    .settings()
                                    .local
                                    .mihomo_binary_path
                                    .as_ref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_default();
                                if let Some(inputs) = this.kernel.inputs.as_ref() {
                                    inputs
                                        .mihomo_binary_path
                                        .update(cx, |s, cx| s.set_value(saved, window, cx));
                                }
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.saved_toast").into_owned(),
                                );
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.kernel.binary_path_error = Some(msg.clone());
                                this.commands.notify_error(msg);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    /// Clears any custom Mihomo binary path override and reverts to automatic discovery.
    pub fn reset_kernel_binary_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.kernel.binary_path_saving {
            return;
        }
        let settings = self.store.read(cx).settings().clone();
        let field = self
            .kernel
            .ensure_inputs(&settings, window, cx)
            .mihomo_binary_path
            .clone();
        field.update(cx, |state, cx| state.set_value("", window, cx));
        self.kernel.dirty.mihomo_binary_path = false;
        self.kernel.binary_path_error = None;
        self.kernel.binary_path_saving = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_set_mihomo_binary_path(None).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel.binary_path_saving = false;
                        match res {
                            Ok(()) => {
                                this.kernel.binary_path_error = None;
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.saved_toast").into_owned(),
                                );
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.kernel.binary_path_error = Some(msg.clone());
                                this.commands.notify_error(msg);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    /// Returns the inline validation error for the delay test timeout, if any.
    pub fn delay_timeout_error(&self) -> Option<&str> {
        self.kernel.delay_timeout_error.as_deref()
    }

    /// Returns the backend error from the most recent kernel behavior save attempt, if any.
    #[must_use]
    pub fn kernel_apply_error(&self) -> Option<&str> {
        self.kernel.kernel_apply_error.as_deref()
    }

    /// Returns `true` while a kernel behavior settings save is in flight.
    #[must_use]
    pub const fn is_kernel_saving(&self) -> bool {
        self.kernel.kernel_saving
    }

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

    /// Returns `true` while a Start / Stop / Restart Kernel operation is in flight.
    #[must_use]
    pub fn is_kernel_lifecycle_busy(&self) -> bool {
        self.kernel.is_kernel_lifecycle_busy()
    }

    /// Reverts unsaved Kernel, DNS, and External Controller drafts back to persisted settings.
    pub fn discard_kernel_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.kernel.clear_dirty();
        self.kernel.binary_path_error = None;
        self.kernel.delay_url_error = None;
        self.kernel.delay_timeout_error = None;
        self.kernel.kernel_apply_error = None;
        self.kernel.dns_apply_error = None;
        self.kernel.ext_ctrl_error = None;
        let settings = self.store.read(cx).settings().clone();
        let syncable = &settings.syncable;
        let local_bin_str = settings
            .local
            .mihomo_binary_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        self.kernel.ext_ctrl_enabled_draft = syncable.external_controller.enabled;
        self.kernel.ext_ctrl_cors_private_draft =
            syncable.external_controller.cors_allow_private_network;
        if let Some(inputs) = self.kernel.inputs.as_ref() {
            reset_single_input(&inputs.mihomo_binary_path, &local_bin_str, window, cx);
            reset_single_input(
                &inputs.delay_test_url,
                &syncable.default_delay_test_url,
                window,
                cx,
            );
            reset_number_input(
                &inputs.delay_test_timeout_ms,
                &syncable.default_delay_test_timeout_ms.to_string(),
                window,
                cx,
            );
            reset_single_input(
                &inputs.dns_fake_ip_range,
                &syncable.dns.fake_ip_range,
                window,
                cx,
            );
            reset_single_input(
                &inputs.dns_fake_ip_filter,
                &format_list_entries(&syncable.dns.fake_ip_filter),
                window,
                cx,
            );
            reset_single_input(
                &inputs.dns_default_nameserver,
                &format_list_entries(&syncable.dns.default_nameserver),
                window,
                cx,
            );
            reset_single_input(
                &inputs.dns_nameserver,
                &format_list_entries(&syncable.dns.nameserver),
                window,
                cx,
            );
            reset_single_input(
                &inputs.dns_direct_nameserver,
                &format_list_entries(&syncable.dns.direct_nameserver),
                window,
                cx,
            );
            reset_single_input(
                &inputs.dns_fallback,
                &format_list_entries(&syncable.dns.fallback),
                window,
                cx,
            );
            reset_multiline_input(
                &inputs.dns_hosts,
                &format_hosts_entries(&syncable.dns.hosts),
                window,
                cx,
            );
            reset_single_input(
                &inputs.ext_ctrl_listen_addr,
                &syncable.external_controller.listen_addr,
                window,
                cx,
            );
            reset_single_input(
                &inputs.ext_ctrl_secret,
                &syncable.external_controller.secret,
                window,
                cx,
            );
            reset_single_input(
                &inputs.ext_ctrl_cors_origins,
                &format_list_entries(&syncable.external_controller.cors_allow_origins),
                window,
                cx,
            );
        }
        cx.notify();
    }

    pub(super) fn save_dirty_kernel_forms(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut ok = true;
        if self.kernel.dirty.mihomo_binary_path {
            self.apply_kernel_binary_path(window, cx);
        }
        if self.kernel.dirty.any_behavior() {
            ok &= self.apply_kernel_form(window, cx);
        }
        if self.kernel.dirty.any_dns() {
            ok &= self.apply_dns_form(window, cx);
        }
        if self.kernel.dirty.any_ext_ctrl() {
            ok &= self.apply_external_controller_form(window, cx);
        }
        ok
    }

    /// Updates the delay test timeout draft input programmatically.
    pub fn set_delay_timeout_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let field = self
            .kernel
            .ensure_inputs(&settings, window, cx)
            .delay_test_timeout_ms
            .clone();
        let value = value.into();
        field.update(cx, |state, cx| state.set_text(value, window, cx));
        self.kernel.dirty.delay_test_timeout_ms = true;
        self.kernel.delay_timeout_error = None;
        self.kernel.kernel_apply_error = None;
        cx.notify();
    }

    /// Restores the default latency probe URL (`http://cp.cloudflare.com/generate_204`) and
    /// timeout (`10000` ms) and persists them immediately.
    pub fn reset_delay_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.kernel.kernel_saving {
            return false;
        }
        let settings = self.store.read(cx).settings().clone();
        let (url_ent, timeout_ent) = {
            let inputs = self.kernel.ensure_inputs(&settings, window, cx);
            (
                inputs.delay_test_url.clone(),
                inputs.delay_test_timeout_ms.clone(),
            )
        };
        url_ent.update(cx, |state, cx| {
            state.set_value(DEFAULT_DELAY_TEST_URL, window, cx);
        });
        timeout_ent.update(cx, |state, cx| {
            state.set_text(DEFAULT_DELAY_TEST_TIMEOUT_MS.to_string(), window, cx);
        });
        self.kernel.dirty.delay_test_url = true;
        self.kernel.dirty.delay_test_timeout_ms = true;
        self.kernel.delay_url_error = None;
        self.kernel.delay_timeout_error = None;
        self.kernel.kernel_apply_error = None;
        self.apply_kernel_form(window, cx)
    }

    /// Validates kernel delay URL/timeout inputs and dispatches [`crate::bridge::CommandDispatcher::request_update_kernel_settings`].
    pub fn apply_kernel_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.kernel.kernel_saving {
            return false;
        }
        let settings = self.store.read(cx).settings().clone();
        let (url_ent, timeout_ent) = {
            let inputs = self.kernel.ensure_inputs(&settings, window, cx);
            (
                inputs.delay_test_url.clone(),
                inputs.delay_test_timeout_ms.clone(),
            )
        };

        let url_raw = url_ent.read(cx).value();
        let Some(delay_url) = validate_http_url(url_raw.as_ref()) else {
            self.kernel.delay_url_error =
                Some(rust_i18n::t!("settings.kernel.delay_url_invalid").into_owned());
            cx.notify();
            return false;
        };

        let timeout_raw = timeout_ent.read(cx).text(cx);
        let Some(timeout_ms) = validate_delay_timeout_ms(timeout_raw.as_ref()) else {
            self.kernel.delay_timeout_error =
                Some(rust_i18n::t!("settings.kernel.delay_timeout_invalid").into_owned());
            cx.notify();
            return false;
        };

        let syncable = &settings.syncable;
        let log_level = syncable.log_level.clone();
        let unified_delay = syncable.unified_delay;
        let auto_close = syncable.auto_close_connections;
        let normalized_url = delay_url.clone();

        self.kernel.delay_url_error = None;
        self.kernel.delay_timeout_error = None;
        self.kernel.kernel_apply_error = None;
        self.kernel.kernel_saving = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_update_kernel_settings(
                        log_level,
                        unified_delay,
                        auto_close,
                        delay_url,
                        timeout_ms,
                    )
                    .await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel.kernel_saving = false;
                        match res {
                            Ok(()) => {
                                this.kernel.kernel_apply_error = None;
                                this.kernel.dirty.delay_test_url = false;
                                this.kernel.dirty.delay_test_timeout_ms = false;
                                url_ent.update(cx, |state, cx| {
                                    state.set_value(normalized_url, window, cx)
                                });
                                timeout_ent.update(cx, |state, cx| {
                                    state.set_value(timeout_ms as f64, window, cx)
                                });
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.saved_toast").into_owned(),
                                );
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.kernel.kernel_apply_error = Some(msg.clone());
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

    /// Starts or stops the proxy kernel asynchronously with an in-flight guard.
    pub fn trigger_kernel_power_toggle(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.kernel.is_kernel_lifecycle_busy() {
            return false;
        }
        let was_running = self.store.read(cx).runtime().kernel_running;
        self.kernel.kernel_power_busy = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res: Result<(), _> = if was_running {
                    commands.request_stop_kernel().await
                } else {
                    commands.request_start_kernel().await.map(|_| ())
                };
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel.kernel_power_busy = false;
                        match res {
                            Ok(()) => {
                                let toast_key = if was_running {
                                    "settings.kernel.kernel_stopped_toast"
                                } else {
                                    "settings.kernel.kernel_started_toast"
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

    /// Restarts the proxy kernel asynchronously with an in-flight guard.
    pub fn trigger_kernel_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.kernel.is_kernel_lifecycle_busy() {
            return false;
        }
        self.kernel.kernel_restarting = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_restart_kernel().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel.kernel_restarting = false;
                        match res {
                            Ok(_) => {
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.kernel.kernel_restarted_toast")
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

    /// Opens the scoped 680px read-only [`ActiveRuntimePreviewSheet`] side sheet.
    pub fn open_active_yaml_preview(&self, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands.clone();
        let sheet = cx.new(|cx| ActiveRuntimePreviewSheet::new(commands, window, cx));
        let spec = SideSheetSpec::new(
            rust_i18n::t!("settings.kernel.active_yaml_title").into_owned(),
            sheet.into(),
        )
        .width(px(680.0));
        self.shell.open_sheet(spec, window, cx);
    }

    /// Triggers an online kernel GeoData update with inline loading spinner protection.
    pub fn trigger_update_geodata(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.kernel.geodata_updating {
            return;
        }
        self.kernel.geodata_updating = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_update_geodata().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel.geodata_updating = false;
                        match res {
                            Ok(()) => {
                                let toast_key = if matches!(
                                    this.store.read(cx).runtime().geo_data,
                                    GeoDataState::PendingRestart { .. }
                                ) {
                                    "settings.kernel.geodata_pending_restart_toast"
                                } else {
                                    "settings.kernel.geodata_updated_toast"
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
    }

    /// Returns `true` when the Advanced External TCP Controller section is expanded.
    #[must_use]
    pub const fn is_external_controller_expanded(&self) -> bool {
        self.kernel.external_controller_expanded
    }

    /// Toggles the collapsed/expanded state of the External TCP Controller section.
    pub fn toggle_external_controller_expanded(&mut self, cx: &mut Context<Self>) {
        self.kernel.external_controller_expanded = !self.kernel.external_controller_expanded;
        cx.notify();
    }

    /// Sets the collapsed/expanded state of the External TCP Controller section explicitly.
    pub fn set_external_controller_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        if self.kernel.external_controller_expanded != expanded {
            self.kernel.external_controller_expanded = expanded;
            cx.notify();
        }
    }

    /// Returns the latest external controller validation/apply error message, if any.
    #[must_use]
    pub fn external_controller_error(&self) -> Option<&str> {
        self.kernel.ext_ctrl_error.as_deref()
    }

    /// Updates the draft external controller enable switch state.
    pub fn set_external_controller_enabled_draft(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.kernel.ext_ctrl_enabled_draft = enabled;
        self.kernel.dirty.ext_ctrl_enabled = true;
        self.kernel.ext_ctrl_error = None;
        cx.notify();
    }

    /// Updates the draft external controller CORS private-network switch state.
    pub fn set_external_controller_cors_private_draft(
        &mut self,
        allow_private: bool,
        cx: &mut Context<Self>,
    ) {
        self.kernel.ext_ctrl_cors_private_draft = allow_private;
        self.kernel.dirty.ext_ctrl_cors_private_network = true;
        self.kernel.ext_ctrl_error = None;
        cx.notify();
    }

    /// Programmatically updates the external controller form fields (for tests or helpers).
    #[allow(clippy::too_many_arguments)]
    pub fn set_external_controller_inputs(
        &mut self,
        enabled: bool,
        listen_addr: &str,
        secret: &str,
        cors_origins: &str,
        cors_private: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let (addr_e, secret_e, cors_e) = {
            let inputs = self.kernel.ensure_inputs(&settings, window, cx);
            (
                inputs.ext_ctrl_listen_addr.clone(),
                inputs.ext_ctrl_secret.clone(),
                inputs.ext_ctrl_cors_origins.clone(),
            )
        };
        self.kernel.ext_ctrl_enabled_draft = enabled;
        self.kernel.ext_ctrl_cors_private_draft = cors_private;
        self.kernel.dirty.ext_ctrl_enabled = true;
        self.kernel.dirty.ext_ctrl_cors_private_network = true;
        addr_e.update(cx, |s, cx| s.set_value(listen_addr.to_owned(), window, cx));
        secret_e.update(cx, |s, cx| s.set_value(secret.to_owned(), window, cx));
        cors_e.update(cx, |s, cx| s.set_value(cors_origins.to_owned(), window, cx));
        self.kernel.dirty.ext_ctrl_listen_addr = true;
        self.kernel.dirty.ext_ctrl_secret = true;
        self.kernel.dirty.ext_ctrl_cors_origins = true;
        self.kernel.ext_ctrl_error = None;
        cx.notify();
    }

    /// Generates a strong random bearer secret and populates the secret input field.
    pub fn generate_external_controller_secret(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let settings = self.store.read(cx).settings().clone();
        let secret_e = self
            .kernel
            .ensure_inputs(&settings, window, cx)
            .ext_ctrl_secret
            .clone();
        let secret = generate_controller_secret();
        secret_e.update(cx, |state, cx| {
            state.set_value(secret.clone(), window, cx);
        });
        self.kernel.dirty.ext_ctrl_secret = true;
        self.kernel.ext_ctrl_error = None;
        cx.notify();
        secret
    }

    /// Validates and persists the opt-in external TCP controller form settings.
    pub fn apply_external_controller_form(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.kernel.ext_ctrl_saving {
            return false;
        }
        let settings = self.store.read(cx).settings().clone();
        let (addr_e, secret_e, cors_e) = {
            let inputs = self.kernel.ensure_inputs(&settings, window, cx);
            (
                inputs.ext_ctrl_listen_addr.clone(),
                inputs.ext_ctrl_secret.clone(),
                inputs.ext_ctrl_cors_origins.clone(),
            )
        };

        let mut cfg = ExternalControllerConfig {
            enabled: self.kernel.ext_ctrl_enabled_draft,
            listen_addr: addr_e.read(cx).value().to_string(),
            secret: secret_e.read(cx).value().to_string(),
            cors_allow_origins: parse_list_entries(cors_e.read(cx).value().as_ref()),
            cors_allow_private_network: self.kernel.ext_ctrl_cors_private_draft,
        };

        if let Err(err) = cfg.normalize_and_validate() {
            self.kernel.ext_ctrl_error = Some(crate::i18n::localize_config_error(&err));
            cx.notify();
            return false;
        }

        self.kernel.ext_ctrl_error = None;
        self.kernel.ext_ctrl_saving = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_update_external_controller_settings(cfg)
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel.ext_ctrl_saving = false;
                        match res {
                            Ok(()) => {
                                this.kernel.ext_ctrl_error = None;
                                this.kernel.dirty.ext_ctrl_enabled = false;
                                this.kernel.dirty.ext_ctrl_listen_addr = false;
                                this.kernel.dirty.ext_ctrl_secret = false;
                                this.kernel.dirty.ext_ctrl_cors_origins = false;
                                this.kernel.dirty.ext_ctrl_cors_private_network = false;
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.external_controller.saved_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.kernel.ext_ctrl_error = Some(msg.clone());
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

    pub(super) fn render_kernel_category(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let settings = self.store.read(cx).settings().clone();
        let _ = self.kernel.ensure_inputs(&settings, window, cx);

        div()
            .id("settings-category-kernel")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(24.0))
            .child(self.render_kernel_binary_card(&settings, cx))
            .child(self.render_kernel_behavior_card(&settings, cx))
            .child(self.render_dns_override_card(&settings, cx))
            .child(self.render_geodata_runtime_card(cx))
            .child(self.render_external_controller_card(&settings, cx))
    }

    fn render_kernel_binary_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let Some(inputs) = self.kernel.inputs.as_ref() else {
            return div().into_any_element();
        };

        let resolution = self.store.read(cx).runtime().kernel_binary.clone();
        let (pill_label, pill_tone) = match &resolution {
            MihomoBinaryResolution::Sidecar(_) => (
                rust_i18n::t!("settings.kernel.binary_source_sidecar").into_owned(),
                TonalPillTone::Success,
            ),
            MihomoBinaryResolution::Custom(_) => (
                rust_i18n::t!("settings.kernel.binary_source_custom").into_owned(),
                TonalPillTone::Primary,
            ),
            MihomoBinaryResolution::SystemPath(_) => (
                rust_i18n::t!("settings.kernel.binary_source_system").into_owned(),
                TonalPillTone::Secondary,
            ),
            MihomoBinaryResolution::NotFound => (
                rust_i18n::t!("settings.kernel.binary_source_missing").into_owned(),
                TonalPillTone::Error,
            ),
        };

        let status_pill = div()
            .id("settings-kernel-binary-status")
            .child(TonalPill::new(pill_label).tone(pill_tone).leading_dot(true));

        let header_trailing = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .when_some(resolution.path(), |el, path| {
                let compact = compact_binary_label(path);
                let full_tip = path.display().to_string();
                el.child(Tooltip::plain(
                    "settings-kernel-binary-resolved-path",
                    TonalPill::new(compact).tone(TonalPillTone::Neutral),
                    full_tip,
                ))
            })
            .child(status_pill)
            .into_any_element();

        let path_field = editorial_text_field(
            "settings-kernel-binary-path",
            rust_i18n::t!("settings.kernel.binary_path_label").into_owned(),
            &inputs.mihomo_binary_path,
            &tokens,
        )
        .invalid(self.kernel.binary_path_error.is_some());

        let apply_view = cx.weak_entity();
        let bin_busy = self.kernel.binary_path_saving;
        let apply_btn = Button::filled(
            "settings-kernel-binary-apply",
            rust_i18n::t!("settings.kernel.binary_apply").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .loading(bin_busy)
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_kernel_binary_path(window, cx);
            });
        });

        let has_custom = settings.local.mihomo_binary_path.is_some();
        let reset_view = cx.weak_entity();
        let reset_btn = has_custom.then(|| {
            Button::tonal(
                "settings-kernel-binary-reset",
                rust_i18n::t!("settings.kernel.binary_reset").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::RESTART_ALT))
            .disabled(self.kernel.binary_path_saving)
            .on_activate(move |window, cx| {
                let _ = reset_view.update(cx, |this, cx| {
                    this.reset_kernel_binary_path(window, cx);
                });
            })
        });

        let mut path_content = div()
            .w_full()
            .flex()
            .flex_col()
            .child(self.target(super::Field::KernelPath, path_field));
        if let Some(err) = self.kernel.binary_path_error.as_ref() {
            path_content =
                path_content.child(div().pt(px(8.0)).child(validation_error_pill(err.clone())));
        }
        let path_row = setting_content_item(
            "settings-kernel-binary-path-row",
            rust_i18n::t!("settings.kernel.binary_path_label").into_owned(),
            path_content,
            &tokens,
        );

        let action_row = setting_content_item(
            "settings-kernel-binary-actions-row",
            rust_i18n::t!("settings.kernel.binary_apply").into_owned(),
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .when_some(reset_btn, |el, btn| el.child(btn))
                .child(apply_btn),
            &tokens,
        );

        let section = ListSection::segmented("settings-kernel-binary-list")
            .item(path_row)
            .item(action_row);

        editorial_list_section(
            rust_i18n::t!("settings.kernel.binary_title").into_owned(),
            Some(header_trailing),
            section,
        )
        .into_any_element()
    }

    fn render_kernel_behavior_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let syncable = &settings.syncable;
        let Some(inputs) = self.kernel.inputs.as_ref() else {
            return div().into_any_element();
        };

        let current_level = match syncable.log_level.as_str() {
            "debug" | "warning" | "error" | "silent" => syncable.log_level.as_str(),
            _ => "info",
        };
        let level_cmd = self.commands.clone();
        let level_syncable = syncable.clone();
        let log_level_tile = setting_choice_tile(
            "settings-kernel-log-level",
            rust_i18n::t!("settings.kernel.log_level_label").into_owned(),
            [
                ChoiceOption::new(
                    "debug",
                    rust_i18n::t!("settings.kernel.log_level.debug").into_owned(),
                ),
                ChoiceOption::new(
                    "info",
                    rust_i18n::t!("settings.kernel.log_level.info").into_owned(),
                ),
                ChoiceOption::new(
                    "warning",
                    rust_i18n::t!("settings.kernel.log_level.warning").into_owned(),
                ),
                ChoiceOption::new(
                    "error",
                    rust_i18n::t!("settings.kernel.log_level.error").into_owned(),
                ),
                ChoiceOption::new(
                    "silent",
                    rust_i18n::t!("settings.kernel.log_level.silent").into_owned(),
                ),
            ],
            current_level,
            &tokens,
            move |selected, _, _| {
                level_cmd.update_kernel_settings(
                    selected.as_ref(),
                    level_syncable.unified_delay,
                    level_syncable.auto_close_connections,
                    level_syncable.default_delay_test_url.clone(),
                    level_syncable.default_delay_test_timeout_ms,
                );
            },
        );

        let ud_cmd = self.commands.clone();
        let ud_syncable = syncable.clone();
        let unified_delay_row = setting_switch_tile(
            "settings-unified-delay",
            rust_i18n::t!("settings.kernel.unified_delay").into_owned(),
            syncable.unified_delay,
            false,
            &tokens,
            move |enabled, _, _| {
                ud_cmd.update_kernel_settings(
                    ud_syncable.log_level.clone(),
                    enabled,
                    ud_syncable.auto_close_connections,
                    ud_syncable.default_delay_test_url.clone(),
                    ud_syncable.default_delay_test_timeout_ms,
                );
            },
        );

        let tc_cmd = self.commands.clone();
        let tcp_concurrent_row = setting_switch_tile(
            "settings-tcp-concurrent",
            rust_i18n::t!("settings.kernel.tcp_concurrent").into_owned(),
            syncable.tcp_concurrent,
            false,
            &tokens,
            move |enabled, _, _| {
                tc_cmd.set_tcp_concurrent(enabled);
            },
        );

        let sniffer_cmd = self.commands.clone();
        let sniffer_mode_tile = setting_choice_tile(
            "settings-sniffer-mode",
            rust_i18n::t!("settings.kernel.sniffer_mode_label").into_owned(),
            [
                ChoiceOption::new(
                    "auto",
                    rust_i18n::t!("settings.kernel.sniffer_mode.auto").into_owned(),
                ),
                ChoiceOption::new(
                    "on",
                    rust_i18n::t!("settings.kernel.sniffer_mode.on").into_owned(),
                ),
                ChoiceOption::new(
                    "off",
                    rust_i18n::t!("settings.kernel.sniffer_mode.off").into_owned(),
                ),
            ],
            syncable.effective_sniffer_mode().as_str(),
            &tokens,
            move |selected, _, _| {
                let mode =
                    verve_core::config::SnifferMode::parse(selected.as_ref()).unwrap_or_default();
                sniffer_cmd.set_sniffer_mode(mode);
            },
        );

        let current_fpm = match syncable.find_process_mode.as_str() {
            "always" | "off" => syncable.find_process_mode.as_str(),
            _ => "strict",
        };
        let fpm_cmd = self.commands.clone();
        let find_process_mode_tile = setting_choice_tile(
            "settings-find-process-mode",
            rust_i18n::t!("settings.kernel.find_process_mode_label").into_owned(),
            [
                ChoiceOption::new(
                    "strict",
                    rust_i18n::t!("settings.kernel.find_process_mode.strict").into_owned(),
                ),
                ChoiceOption::new(
                    "always",
                    rust_i18n::t!("settings.kernel.find_process_mode.always").into_owned(),
                ),
                ChoiceOption::new(
                    "off",
                    rust_i18n::t!("settings.kernel.find_process_mode.off").into_owned(),
                ),
            ],
            current_fpm,
            &tokens,
            move |selected, _, _| {
                fpm_cmd.set_find_process_mode(selected.as_ref());
            },
        );

        let ac_cmd = self.commands.clone();
        let ac_syncable = syncable.clone();
        let auto_close_row = setting_switch_tile(
            "settings-auto-close-connections",
            rust_i18n::t!("settings.kernel.auto_close_connections").into_owned(),
            ac_syncable.auto_close_connections,
            false,
            &tokens,
            move |enabled, _, _| {
                ac_cmd.update_kernel_settings(
                    ac_syncable.log_level.clone(),
                    ac_syncable.unified_delay,
                    enabled,
                    ac_syncable.default_delay_test_url.clone(),
                    ac_syncable.default_delay_test_timeout_ms,
                );
            },
        );

        let delay_url_field = editorial_text_field(
            "settings-delay-test-url",
            rust_i18n::t!("settings.kernel.delay_url_label").into_owned(),
            &inputs.delay_test_url,
            &tokens,
        )
        .invalid(self.kernel.delay_url_error.is_some());

        let delay_timeout_field = editorial_number_input(
            "settings-delay-test-timeout",
            rust_i18n::t!("settings.kernel.delay_timeout_label").into_owned(),
            &inputs.delay_test_timeout_ms,
            &tokens,
        )
        .placeholder(rust_i18n::t!("settings.kernel.delay_timeout_placeholder").into_owned())
        .invalid(self.kernel.delay_timeout_error.is_some());

        let mut probe_content =
            div().w_full().flex().flex_col().child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(240.0))
                            .child(self.target(super::Field::DelayUrl, delay_url_field)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(div().w(px(184.0)).max_w_full().child(
                                self.target(super::Field::DelayTimeout, delay_timeout_field),
                            ))
                            .child(TonalPill::new("ms").tone(TonalPillTone::Secondary)),
                    ),
            );
        if self.kernel.delay_url_error.is_some() || self.kernel.delay_timeout_error.is_some() {
            let mut errs = div().pt(px(8.0)).flex().flex_row().flex_wrap().gap(px(8.0));
            if let Some(err) = self.kernel.delay_url_error.as_ref() {
                errs = errs.child(validation_error_pill(err.clone()));
            }
            if let Some(err) = self.kernel.delay_timeout_error.as_ref() {
                errs = errs.child(validation_error_pill(err.clone()));
            }
            probe_content = probe_content.child(errs);
        }
        let probe_row = setting_content_item(
            "settings-kernel-probe-row",
            rust_i18n::t!("settings.kernel.delay_url_label").into_owned(),
            probe_content,
            &tokens,
        );

        let kernel_busy = self.kernel.kernel_saving;
        let reset_view = cx.weak_entity();
        let reset_delay_btn = Button::tonal(
            "settings-delay-defaults-reset",
            rust_i18n::t!("settings.kernel.reset_delay_defaults").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .disabled(kernel_busy)
        .on_activate(move |window, cx| {
            let _ = reset_view.update(cx, |this, cx| {
                this.reset_delay_defaults(window, cx);
            });
        });

        let apply_view = cx.weak_entity();
        let apply_btn = Button::filled(
            "settings-kernel-apply",
            rust_i18n::t!("settings.kernel.apply").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .loading(kernel_busy)
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_kernel_form(window, cx);
            });
        });

        let mut action_content = div().w_full().flex().flex_col();
        if let Some(err) = self.kernel.kernel_apply_error.as_ref() {
            action_content = action_content.child(
                div().pb(px(10.0)).child(
                    tonal_banner(
                        "settings-kernel-apply-error",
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
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(reset_delay_btn)
                .child(apply_btn),
        );
        let action_row = setting_content_item(
            "settings-kernel-actions-row",
            rust_i18n::t!("settings.kernel.apply").into_owned(),
            action_content,
            &tokens,
        );

        let section = ListSection::segmented("settings-kernel-behavior-list")
            .item(self.target_choice(super::Field::LogLevel, log_level_tile))
            .item(self.target_switch(super::Field::UnifiedDelay, unified_delay_row))
            .item(self.target_switch(super::Field::TcpConcurrent, tcp_concurrent_row))
            .item(self.target_choice(super::Field::Sniffer, sniffer_mode_tile))
            .item(self.target_choice(super::Field::FindProcess, find_process_mode_tile))
            .item(self.target_switch(super::Field::AutoClose, auto_close_row))
            .item(probe_row)
            .item(action_row);

        editorial_list_section(
            rust_i18n::t!("settings.kernel.title").into_owned(),
            None,
            section,
        )
        .into_any_element()
    }

    fn render_dns_override_card(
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
            .child(self.target(super::Field::DnsQuery, query_dns_btn))
            .child(self.target(super::Field::DnsYaml, edit_yaml_btn));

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
            self.target(super::Field::DnsMode, mode_selector),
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
                    self.target(super::Field::EnhancedMode, enhanced_selector),
                    &tokens,
                ))
                .item(self.target_switch(super::Field::RespectRules, respect_rules_row));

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
                revealed_list =
                    revealed_list.item(setting_content_item(
                        "settings-dns-fake-ip-row",
                        rust_i18n::t!("settings.dns.fake_ip_range_label").into_owned(),
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(12.0))
                            .child(
                                div().w(px(200.0)).max_w_full().child(
                                    self.target(super::Field::FakeIpRange, fake_ip_range_field),
                                ),
                            )
                            .child(div().flex_1().min_w(px(220.0)).child(
                                self.target(super::Field::FakeIpFilter, fake_ip_filter_field),
                            )),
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
                                .child(self.target(super::Field::DefaultNs, default_ns_field)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(220.0))
                                .child(self.target(super::Field::Nameserver, nameserver_field)),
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
                                .child(self.target(super::Field::DirectNs, direct_ns_field)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(220.0))
                                .child(self.target(super::Field::Fallback, fallback_field)),
                        ),
                    &tokens,
                ))
                .item(setting_content_item(
                    "settings-dns-hosts-row",
                    rust_i18n::t!("settings.dns.hosts_label").into_owned(),
                    self.target(super::Field::Hosts, hosts_field),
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
        .trailing(self.target(super::Field::Dns, dns_switch))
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

    fn render_geodata_runtime_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let runtime = self.store.read(cx).runtime().clone();
        let syncable = self.store.read(cx).settings().syncable.clone();
        let kernel_running = runtime.kernel_running;
        let lifecycle_busy =
            self.kernel.is_kernel_lifecycle_busy() || runtime.kernel_transition.is_busy();

        let geo_view = cx.weak_entity();
        let geo_busy = self.kernel.geodata_updating
            || matches!(runtime.geo_data, GeoDataState::Downloading { .. });
        let geodata_btn = Button::tonal(
            "settings-update-geodata",
            rust_i18n::t!("settings.kernel.update_geodata").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CLOUD_DOWNLOAD))
        .loading(geo_busy)
        .disabled(lifecycle_busy || geo_busy)
        .on_activate(move |window, cx| {
            let _ = geo_view.update(cx, |this, cx| {
                this.trigger_update_geodata(window, cx);
            });
        });

        let geo_interval_cmd = self.commands.clone();
        let current_geo_interval = match syncable.geo_auto_update_interval_days {
            0 => "0",
            3 => "3",
            14 => "14",
            30 => "30",
            _ => "7",
        };
        let geo_auto_update_tile = setting_choice_tile(
            "settings-geo-auto-update-interval",
            rust_i18n::t!("settings.kernel.geo_auto_update_label").into_owned(),
            [
                ChoiceOption::new(
                    "0",
                    rust_i18n::t!("settings.kernel.geo_auto_update.off").into_owned(),
                ),
                ChoiceOption::new(
                    "3",
                    rust_i18n::t!("settings.kernel.geo_auto_update.days_3").into_owned(),
                ),
                ChoiceOption::new(
                    "7",
                    rust_i18n::t!("settings.kernel.geo_auto_update.days_7").into_owned(),
                ),
                ChoiceOption::new(
                    "14",
                    rust_i18n::t!("settings.kernel.geo_auto_update.days_14").into_owned(),
                ),
                ChoiceOption::new(
                    "30",
                    rust_i18n::t!("settings.kernel.geo_auto_update.days_30").into_owned(),
                ),
            ],
            current_geo_interval,
            &tokens,
            move |selected, _, _| {
                if let Ok(days) = selected.parse::<u32>() {
                    geo_interval_cmd.set_geo_auto_update_interval_days(days);
                }
            },
        );

        let preview_view = cx.weak_entity();
        let preview_btn = Button::tonal(
            "settings-preview-active-yaml",
            rust_i18n::t!("settings.kernel.preview_active_yaml").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::DESCRIPTION))
        .on_activate(move |window, cx| {
            let _ = preview_view.update(cx, |this, cx| {
                this.open_active_yaml_preview(window, cx);
            });
        });

        let power_view = cx.weak_entity();
        let power_busy = self.kernel.kernel_power_busy
            || matches!(
                runtime.kernel_transition,
                KernelTransitionState::Starting | KernelTransitionState::Stopping
            );
        let power_label = if kernel_running {
            rust_i18n::t!("settings.kernel.stop_kernel").into_owned()
        } else {
            rust_i18n::t!("settings.kernel.start_kernel").into_owned()
        };
        let power_icon = if kernel_running {
            symbol_icon(Symbol::STOP)
        } else {
            symbol_icon(Symbol::PLAY_ARROW)
        };
        let power_btn = if kernel_running {
            Button::tonal("settings-kernel-power-toggle", power_label).tone(SemanticTone::Danger)
        } else {
            Button::filled("settings-kernel-power-toggle", power_label)
        }
        .size(ControlSize::Small)
        .leading_icon(power_icon)
        .loading(power_busy)
        .disabled(lifecycle_busy && !power_busy)
        .on_activate(move |window, cx| {
            let _ = power_view.update(cx, |this, cx| {
                this.trigger_kernel_power_toggle(window, cx);
            });
        });

        let restart_view = cx.weak_entity();
        let restart_busy = self.kernel.kernel_restarting
            || matches!(runtime.kernel_transition, KernelTransitionState::Restarting);
        let restart_btn = Button::tonal(
            "settings-kernel-restart",
            rust_i18n::t!("settings.kernel.restart_kernel").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .loading(restart_busy)
        .disabled(lifecycle_busy && !restart_busy)
        .on_activate(move |window, cx| {
            let _ = restart_view.update(cx, |this, cx| {
                this.trigger_kernel_restart(window, cx);
            });
        });

        let mut section = ListSection::segmented("settings-kernel-runtime-list");

        if let Some(exit_reason) = self.visible_service_last_exit_reason(&runtime) {
            let dismiss_view = cx.weak_entity();
            section = section.item(setting_content_item(
                "settings-kernel-last-exit-row",
                rust_i18n::t!("settings.service.last_exit_reason_title").into_owned(),
                tonal_banner(
                    "settings-kernel-service-last-exit-reason",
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

        if let GeoDataState::PendingRestart { pending_count } = runtime.geo_data {
            let apply_view = cx.weak_entity();
            let mut banner = tonal_banner(
                "settings-geodata-pending-restart",
                rust_i18n::t!(
                    "settings.kernel.geodata_pending_restart_banner",
                    count = pending_count
                )
                .into_owned(),
                SemanticTone::Warning,
            )
            .icon(symbol_icon(Symbol::UPDATE));
            if kernel_running {
                banner = banner.action(
                    rust_i18n::t!("settings.kernel.geodata_restart_apply_btn").into_owned(),
                    move |window, cx| {
                        let _ = apply_view.update(cx, |this, cx| {
                            this.trigger_kernel_restart(window, cx);
                        });
                    },
                );
            }
            section = section.item(setting_content_item(
                "settings-geodata-pending-row",
                rust_i18n::t!("settings.kernel.update_geodata").into_owned(),
                banner,
                &tokens,
            ));
        }

        section = section
            .item(self.target_choice(super::Field::GeoUpdate, geo_auto_update_tile))
            .item(setting_content_item(
                "settings-kernel-runtime-actions-row",
                rust_i18n::t!("settings.kernel.runtime_title").into_owned(),
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(power_btn)
                    .child(restart_btn)
                    .child(self.target(super::Field::GeoData, geodata_btn))
                    .child(self.target(super::Field::ActiveYaml, preview_btn)),
                &tokens,
            ));

        editorial_list_section(
            rust_i18n::t!("settings.kernel.runtime_title").into_owned(),
            None,
            section,
        )
    }

    fn render_external_controller_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let saved_enabled = settings.syncable.external_controller.enabled;
        let expanded = self.kernel.external_controller_expanded;
        let ext_ctrl_title: SharedString = rust_i18n::t!("settings.external_controller.title")
            .into_owned()
            .into();

        let status_pill = if saved_enabled {
            let addr = settings.syncable.external_controller.listen_addr.trim();
            let label = if addr.is_empty() {
                rust_i18n::t!("settings.external_controller.status_enabled").into_owned()
            } else {
                addr.to_owned()
            };
            TonalPill::new(label)
                .tone(TonalPillTone::Primary)
                .leading_dot(true)
        } else {
            TonalPill::new(
                rust_i18n::t!("settings.external_controller.status_disabled").into_owned(),
            )
            .tone(TonalPillTone::Neutral)
        };

        let toggle_view = cx.weak_entity();
        let mut collapsible = editorial_collapsible(
            "settings-ext-ctrl-collapsible",
            ext_ctrl_title.clone(),
            expanded,
        )
        .header_content(
            Text::title_small(ext_ctrl_title)
                .emphasized(true)
                .color(ColorRole::OnSurface),
        )
        .trailing(status_pill)
        .colors(editorial_collapsible_colors(&tokens))
        .content_padding(LogicalEdges::new(4.0, 10.0, 10.0, 10.0))
        .on_open_change(move |next_open, _, cx| {
            let _ = toggle_view.update(cx, |this, cx| {
                this.set_external_controller_expanded(next_open, cx);
            });
        });

        if let Some(inputs) = self.kernel.inputs.as_ref() {
            let enable_view = cx.weak_entity();
            let enable_row = setting_switch_tile(
                "settings-ext-ctrl-enabled",
                rust_i18n::t!("settings.external_controller.enabled").into_owned(),
                self.kernel.ext_ctrl_enabled_draft,
                false,
                &tokens,
                move |enabled, _, cx| {
                    let _ = enable_view.update(cx, |this, cx| {
                        this.set_external_controller_enabled_draft(enabled, cx);
                    });
                },
            );

            let private_view = cx.weak_entity();
            let cors_private_row = setting_switch_tile(
                "settings-ext-ctrl-cors-private",
                rust_i18n::t!("settings.external_controller.cors_private_network").into_owned(),
                self.kernel.ext_ctrl_cors_private_draft,
                false,
                &tokens,
                move |enabled, _, cx| {
                    let _ = private_view.update(cx, |this, cx| {
                        this.set_external_controller_cors_private_draft(enabled, cx);
                    });
                },
            );

            let listen_addr_field = editorial_text_field(
                "settings-ext-ctrl-listen-addr",
                rust_i18n::t!("settings.external_controller.listen_addr_label").into_owned(),
                &inputs.ext_ctrl_listen_addr,
                &tokens,
            );

            // Zero permanent supporting_text prose; validation errors surface
            // cleanly via the conditional error banner only when invalid.
            let secret_field = editorial_secure_field(
                "settings-ext-ctrl-secret",
                rust_i18n::t!("settings.external_controller.secret_label").into_owned(),
                &inputs.ext_ctrl_secret,
                &tokens,
            )
            .invalid(self.kernel.ext_ctrl_error.is_some());

            let gen_view = cx.weak_entity();
            let gen_secret_btn = Button::tonal(
                "settings-ext-ctrl-generate-secret",
                rust_i18n::t!("settings.external_controller.generate_secret_btn").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::KEY))
            .on_activate(move |window, cx| {
                let _ = gen_view.update(cx, |this, cx| {
                    this.generate_external_controller_secret(window, cx);
                });
            });

            let cors_origins_field = editorial_text_field(
                "settings-ext-ctrl-cors-origins",
                rust_i18n::t!("settings.external_controller.cors_origins_label").into_owned(),
                &inputs.ext_ctrl_cors_origins,
                &tokens,
            );

            let apply_view = cx.weak_entity();
            let ext_busy = self.kernel.ext_ctrl_saving;
            let apply_btn = Button::filled(
                "settings-ext-ctrl-apply",
                rust_i18n::t!("settings.external_controller.apply").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::CHECK))
            .loading(ext_busy)
            .on_activate(move |window, cx| {
                let _ = apply_view.update(cx, |this, cx| {
                    this.apply_external_controller_form(window, cx);
                });
            });

            let mut action_content = div().w_full().flex().flex_col();
            if let Some(err) = self.kernel.ext_ctrl_error.as_ref() {
                action_content = action_content.child(
                    div().pb(px(10.0)).child(
                        tonal_banner("settings-ext-ctrl-error", err.clone(), SemanticTone::Danger)
                            .icon(symbol_icon(Symbol::ERROR)),
                    ),
                );
            }
            action_content = action_content.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(apply_btn),
            );

            let revealed_list =
                ListSection::segmented("settings-ext-ctrl-form-list")
                    .item(self.target_switch(super::Field::Controller, enable_row))
                    .item(setting_control_item(
                        "settings-panel-row",
                        rust_i18n::t!("settings.panel.title").into_owned(),
                        self.target(super::Field::Panel, self.panel_button(cx)),
                        &tokens,
                    ))
                    .item(self.target_switch(super::Field::CorsPrivate, cors_private_row))
                    .item(setting_content_item(
                        "settings-ext-ctrl-network-row",
                        rust_i18n::t!("settings.external_controller.listen_addr_label")
                            .into_owned(),
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(12.0))
                            .child(div().w(px(220.0)).max_w_full().child(
                                self.target(super::Field::ControllerAddress, listen_addr_field),
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(220.0))
                                    .child(self.target(super::Field::Cors, cors_origins_field)),
                            ),
                        &tokens,
                    ))
                    .item(setting_content_item(
                        "settings-ext-ctrl-secret-row",
                        rust_i18n::t!("settings.external_controller.secret_label").into_owned(),
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div().flex_1().min_w(px(240.0)).child(
                                    self.target(super::Field::ControllerSecret, secret_field),
                                ),
                            )
                            .child(gen_secret_btn),
                        &tokens,
                    ))
                    .item(setting_content_item(
                        "settings-ext-ctrl-actions-row",
                        rust_i18n::t!("settings.external_controller.apply").into_owned(),
                        action_content,
                        &tokens,
                    ));

            collapsible = collapsible.content(revealed_list);
        }

        div()
            .id("settings-ext-ctrl-card")
            .w_full()
            .child(collapsible)
    }
}

fn compact_binary_label(path: &Path) -> String {
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy())
        .unwrap_or_else(|| path.to_string_lossy());
    if let Some(parent_name) = path.parent().and_then(|p| p.file_name()) {
        format!("{}/{}", parent_name.to_string_lossy(), file_name)
    } else {
        file_name.into_owned()
    }
}
