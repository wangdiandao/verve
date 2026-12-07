//! Kernel & Overrides settings category: scoped form state, log level, unified delay,
//! progressive-disclosure DNS override (collapsed when disabled), GeoData & runtime actions,
//! and collapsed-by-default External TCP Controller.

use std::path::{Path, PathBuf};

use gpui::{
    AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, Styled, Subscription, Window, div, prelude::FluentBuilder, px,
};
use gpui_material::{
    Banner, Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ControlSize, SemanticTone,
    TextAreaState, TextField, TextFieldEvent, TextFieldState, TextFieldVariant, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{DnsConfig, ExternalControllerConfig};
use verve_core::{MihomoBinaryResolution, Revision, SettingsSlice};
use verve_ui_kit::{
    InlineFieldRow, SectionCard, SwitchGroup, SwitchRow, segmented_group, theme_tokens,
};

use super::SettingsView;
use super::dns_query_sheet::DnsQuerySheet;
use super::dns_sheet::{ActiveRuntimePreviewSheet, DnsYamlEditorSheet};
use super::validators::{
    format_hosts_entries, format_list_entries, generate_controller_secret, parse_hosts_entries,
    parse_list_entries, sync_multiline_input, sync_single_input, validate_delay_timeout_ms,
    validate_http_url,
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

pub(super) struct KernelInputs {
    pub(super) mihomo_binary_path: Entity<TextFieldState>,
    pub(super) delay_test_url: Entity<TextFieldState>,
    pub(super) delay_test_timeout_ms: Entity<TextFieldState>,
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
                TextFieldState::new(window, cx)
                    .default_value(syncable.default_delay_test_timeout_ms.to_string())
                    .placeholder(
                        rust_i18n::t!("settings.kernel.delay_timeout_placeholder").into_owned(),
                    )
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
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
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
            sync_single_input(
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
                                let msg = err.to_string();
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
                                let msg = err.to_string();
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
        field.update(cx, |state, cx| state.set_value(value, window, cx));
        self.kernel.dirty.delay_test_timeout_ms = true;
        self.kernel.delay_timeout_error = None;
        self.kernel.kernel_apply_error = None;
        cx.notify();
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

        let timeout_raw = timeout_ent.read(cx).value();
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
                                    state.set_value(timeout_ms.to_string(), window, cx)
                                });
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.saved_toast").into_owned(),
                                );
                            }
                            Err(err) => {
                                let msg = err.to_string();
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
                                let msg = err.to_string();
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
                                let msg = err.to_string();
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
                                this.commands.notify_error(err.to_string());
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
                                this.commands.notify_error(err.to_string());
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
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.kernel.geodata_updated_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.commands.notify_error(err.to_string());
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
            self.kernel.ext_ctrl_error = Some(err.to_string());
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
                                let msg = err.to_string();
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
            .flex()
            .flex_col()
            .gap(px(14.0))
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
            return SectionCard::new();
        };

        let resolution = self.store.read(cx).runtime().kernel_binary.clone();
        let (pill_label, pill_bg, pill_fg) = match &resolution {
            MihomoBinaryResolution::Sidecar(_) => (
                rust_i18n::t!("settings.kernel.binary_source_sidecar").into_owned(),
                tokens.success_container,
                tokens.on_success_container,
            ),
            MihomoBinaryResolution::Custom(_) => (
                rust_i18n::t!("settings.kernel.binary_source_custom").into_owned(),
                tokens.primary_container,
                tokens.on_primary_container,
            ),
            MihomoBinaryResolution::SystemPath(_) => (
                rust_i18n::t!("settings.kernel.binary_source_system").into_owned(),
                tokens.secondary_container,
                tokens.on_secondary_container,
            ),
            MihomoBinaryResolution::NotFound => (
                rust_i18n::t!("settings.kernel.binary_source_missing").into_owned(),
                tokens.error_container,
                tokens.on_error_container,
            ),
        };

        let status_pill = div()
            .id("settings-kernel-binary-status")
            .flex_none()
            .px(px(10.0))
            .py(px(3.0))
            .rounded_full()
            .bg(pill_bg)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(pill_fg)
            .child(pill_label);

        let header_trailing = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .when_some(resolution.path(), |el, path| {
                let compact = compact_binary_label(path);
                let full_tip = path.display().to_string();
                el.child(Tooltip::plain(
                    "settings-kernel-binary-resolved-path",
                    div()
                        .max_w(px(260.0))
                        .truncate()
                        .text_xs()
                        .text_color(tokens.on_surface_variant)
                        .child(compact),
                    full_tip,
                ))
            })
            .child(status_pill);

        let mut path_field = TextField::outlined(
            "settings-kernel-binary-path",
            rust_i18n::t!("settings.kernel.binary_path_label").into_owned(),
            &inputs.mihomo_binary_path,
        );
        if let Some(err) = self.kernel.binary_path_error.as_ref() {
            path_field = path_field.error(err.clone());
        }

        let apply_view = cx.weak_entity();
        let apply_btn = Button::filled(
            "settings-kernel-binary-apply",
            rust_i18n::t!("settings.kernel.binary_apply").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .loading(self.kernel.binary_path_saving)
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_kernel_binary_path(window, cx);
            });
        });

        let has_custom = settings.local.mihomo_binary_path.is_some();
        let reset_view = cx.weak_entity();
        let reset_btn = has_custom.then(|| {
            Button::outlined(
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

        SectionCard::new()
            .title(rust_i18n::t!("settings.kernel.binary_title").into_owned())
            .header_trailing(header_trailing)
            .child(path_field)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(apply_btn)
                    .when_some(reset_btn, |el, btn| el.child(btn)),
            )
    }

    fn render_kernel_behavior_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let syncable = &settings.syncable;
        let Some(inputs) = self.kernel.inputs.as_ref() else {
            return SectionCard::new();
        };

        let current_level = match syncable.log_level.as_str() {
            "debug" | "warning" | "error" => syncable.log_level.as_str(),
            _ => "info",
        };
        let level_cmd = self.commands.clone();
        let level_syncable = syncable.clone();
        let log_level_selector = segmented_group(
            ButtonGroup::connected(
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
            .size(ControlSize::Small)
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
            }),
        );

        let ud_cmd = self.commands.clone();
        let ud_syncable = syncable.clone();
        let unified_delay_row = SwitchRow::new(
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
        let ac_syncable = syncable.clone();
        let auto_close_row = SwitchRow::new(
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
        if let Some(err) = self.kernel.delay_url_error.as_ref() {
            delay_url_field = delay_url_field.error(err.clone());
        }

        let mut delay_timeout_field = TextField::outlined(
            "settings-delay-test-timeout",
            rust_i18n::t!("settings.kernel.delay_timeout_label").into_owned(),
            &inputs.delay_test_timeout_ms,
        );
        if let Some(err) = self.kernel.delay_timeout_error.as_ref() {
            delay_timeout_field = delay_timeout_field.error(err.clone());
        }

        let apply_view = cx.weak_entity();
        let apply_btn = Button::filled(
            "settings-kernel-apply",
            rust_i18n::t!("settings.kernel.apply").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .loading(self.kernel.kernel_saving)
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_kernel_form(window, cx);
            });
        });

        let mut card = SectionCard::new()
            .title(rust_i18n::t!("settings.kernel.title").into_owned())
            .child(InlineFieldRow::new(
                rust_i18n::t!("settings.kernel.log_level_label").into_owned(),
                log_level_selector,
            ))
            .child(
                SwitchGroup::new()
                    .row(unified_delay_row)
                    .row(auto_close_row),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(12.0))
                    .child(div().flex_1().min_w(px(260.0)).child(delay_url_field))
                    .child(div().w(px(180.0)).max_w_full().child(delay_timeout_field)),
            );

        if let Some(err) = self.kernel.kernel_apply_error.as_ref() {
            card = card.child(
                Banner::new("settings-kernel-apply-error", err.clone())
                    .tone(SemanticTone::Danger)
                    .icon(symbol_icon(Symbol::ERROR)),
            );
        }

        card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(apply_btn),
        )
    }

    fn render_dns_override_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let dns = &settings.syncable.dns;
        let Some(inputs) = self.kernel.inputs.as_ref() else {
            return SectionCard::new();
        };

        let enable_cmd = self.commands.clone();
        let enable_dns = dns.clone();
        let enable_row = SwitchRow::new(
            "settings-dns-enabled",
            rust_i18n::t!("settings.dns.enabled").into_owned(),
            dns.enabled,
        )
        .on_change(move |enabled, _, _| {
            let mut next = enable_dns.clone();
            next.enabled = enabled;
            enable_cmd.update_dns_settings(next);
        });

        let query_dns_view = cx.weak_entity();
        let query_dns_btn = Button::outlined(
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
            .child(query_dns_btn)
            .child(edit_yaml_btn);

        let mut card = SectionCard::new()
            .title(rust_i18n::t!("settings.dns.title").into_owned())
            .header_trailing(header_actions)
            .child(SwitchGroup::new().row(enable_row));

        // Progressive disclosure: collapse the 7-field DNS form when DNS override is disabled.
        if !dns.enabled {
            return card;
        }

        let current_mode = if dns.mode.eq_ignore_ascii_case("yaml") {
            "yaml"
        } else {
            "form"
        };
        let mode_cmd = self.commands.clone();
        let mode_dns = dns.clone();
        let mode_selector = segmented_group(
            ButtonGroup::connected(
                "settings-dns-mode",
                rust_i18n::t!("settings.dns.mode_label").into_owned(),
                [
                    ButtonGroupItem::new(
                        "form",
                        rust_i18n::t!("settings.dns.mode.form").into_owned(),
                    ),
                    ButtonGroupItem::new(
                        "yaml",
                        rust_i18n::t!("settings.dns.mode.yaml").into_owned(),
                    ),
                ],
            )
            .size(ControlSize::Small)
            .selection(ButtonGroupSelection::SingleRequired, [current_mode.into()])
            .on_change(move |selected, _, _| {
                if let Some(first) = selected.first() {
                    let mut next = mode_dns.clone();
                    next.mode = first.as_ref().to_owned();
                    mode_cmd.update_dns_settings(next);
                }
            }),
        );

        card = card.child(InlineFieldRow::new(
            rust_i18n::t!("settings.dns.mode_label").into_owned(),
            mode_selector,
        ));

        if current_mode == "form" {
            let current_enhanced = if dns.enhanced_mode.eq_ignore_ascii_case("redir-host") {
                "redir-host"
            } else {
                "fake-ip"
            };
            let enh_cmd = self.commands.clone();
            let enh_dns = dns.clone();
            let enhanced_selector = segmented_group(
                ButtonGroup::connected(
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
                .size(ControlSize::Small)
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
                }),
            );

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
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::CHECK))
            .loading(self.kernel.dns_saving)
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
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::RESTART_ALT))
            .disabled(self.kernel.dns_saving)
            .on_activate(move |window, cx| {
                let _ = defaults_view.update(cx, |this, cx| {
                    this.apply_dns_safe_defaults(window, cx);
                });
            });

            card = card
                .child(InlineFieldRow::new(
                    rust_i18n::t!("settings.dns.enhanced_mode_label").into_owned(),
                    enhanced_selector,
                ))
                .when(current_enhanced == "fake-ip", |card| {
                    card.child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(12.0))
                            .child(div().w(px(200.0)).max_w_full().child(fake_ip_range_field))
                            .child(div().flex_1().min_w(px(220.0)).child(fake_ip_filter_field)),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(12.0))
                        .child(div().flex_1().min_w(px(220.0)).child(default_ns_field))
                        .child(div().flex_1().min_w(px(220.0)).child(nameserver_field)),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(12.0))
                        .child(div().flex_1().min_w(px(220.0)).child(direct_ns_field))
                        .child(div().flex_1().min_w(px(220.0)).child(fallback_field)),
                )
                .child(hosts_field);

            if let Some(err) = self.kernel.dns_apply_error.as_ref() {
                card = card.child(
                    Banner::new("settings-dns-apply-error", err.clone())
                        .tone(SemanticTone::Danger)
                        .icon(symbol_icon(Symbol::ERROR)),
                );
            }

            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(apply_btn)
                    .child(defaults_btn),
            );
        }

        card
    }

    fn render_geodata_runtime_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let runtime = self.store.read(cx).runtime().clone();
        let kernel_running = runtime.kernel_running;
        let lifecycle_busy = self.kernel.is_kernel_lifecycle_busy();

        let geo_view = cx.weak_entity();
        let geodata_btn = Button::tonal(
            "settings-update-geodata",
            rust_i18n::t!("settings.kernel.update_geodata").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CLOUD_DOWNLOAD))
        .loading(self.kernel.geodata_updating)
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
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::DESCRIPTION))
        .on_activate(move |window, cx| {
            let _ = preview_view.update(cx, |this, cx| {
                this.open_active_yaml_preview(window, cx);
            });
        });

        let power_view = cx.weak_entity();
        let power_btn = if kernel_running {
            Button::outlined(
                "settings-kernel-power-toggle",
                rust_i18n::t!("settings.kernel.stop_kernel").into_owned(),
            )
            .leading_icon(symbol_icon(Symbol::STOP))
        } else {
            Button::filled(
                "settings-kernel-power-toggle",
                rust_i18n::t!("settings.kernel.start_kernel").into_owned(),
            )
            .leading_icon(symbol_icon(Symbol::PLAY_ARROW))
        }
        .size(ControlSize::Small)
        .loading(self.kernel.kernel_power_busy)
        .disabled(lifecycle_busy && !self.kernel.kernel_power_busy)
        .on_activate(move |window, cx| {
            let _ = power_view.update(cx, |this, cx| {
                this.trigger_kernel_power_toggle(window, cx);
            });
        });

        let restart_view = cx.weak_entity();
        let restart_btn = Button::outlined(
            "settings-kernel-restart",
            rust_i18n::t!("settings.kernel.restart_kernel").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .loading(self.kernel.kernel_restarting)
        .disabled(lifecycle_busy && !self.kernel.kernel_restarting)
        .on_activate(move |window, cx| {
            let _ = restart_view.update(cx, |this, cx| {
                this.trigger_kernel_restart(window, cx);
            });
        });

        let mut card =
            SectionCard::new().title(rust_i18n::t!("settings.kernel.runtime_title").into_owned());

        if let Some(exit_reason) = runtime
            .service_last_exit_reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            card = card.child(
                Banner::new(
                    "settings-kernel-service-last-exit-reason",
                    exit_reason.to_owned(),
                )
                .title(rust_i18n::t!("settings.service.last_exit_reason_title").into_owned())
                .tone(SemanticTone::Warning)
                .icon(symbol_icon(Symbol::WARNING)),
            );
        }

        card.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(power_btn)
                .child(restart_btn)
                .child(geodata_btn)
                .child(preview_btn),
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
        let toggle_btn = Button::text(
            "settings-ext-ctrl-header",
            rust_i18n::t!("settings.external_controller.title").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(chevron))
        .on_activate(move |_, cx| {
            let _ = toggle_view.update(cx, |this, cx| {
                this.toggle_external_controller_expanded(cx);
            });
        });

        let security_tip = rust_i18n::t!("settings.external_controller.security_hint").into_owned();
        let shield_badge = Tooltip::plain(
            "settings-ext-ctrl-shield-hint",
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(24.0))
                .rounded_full()
                .text_color(tokens.on_surface_variant)
                .child(symbol_icon(Symbol::SHIELD).size(px(16.0))),
            security_tip,
        );

        let header = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(toggle_btn)
                    .child(shield_badge),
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
            .p(px(14.0))
            .rounded(px(16.0))
            .bg(tokens.surface_container_low)
            .border_1()
            .border_color(tokens.outline_variant)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(header);

        if !expanded {
            return card;
        }

        let Some(inputs) = self.kernel.inputs.as_ref() else {
            return card;
        };

        let enable_view = cx.weak_entity();
        let enable_row = SwitchRow::new(
            "settings-ext-ctrl-enabled",
            rust_i18n::t!("settings.external_controller.enabled").into_owned(),
            self.kernel.ext_ctrl_enabled_draft,
        )
        .on_change(move |enabled, _, cx| {
            let _ = enable_view.update(cx, |this, cx| {
                this.set_external_controller_enabled_draft(enabled, cx);
            });
        });

        let private_view = cx.weak_entity();
        let cors_private_row = SwitchRow::new(
            "settings-ext-ctrl-cors-private",
            rust_i18n::t!("settings.external_controller.cors_private_network").into_owned(),
            self.kernel.ext_ctrl_cors_private_draft,
        )
        .on_change(move |enabled, _, cx| {
            let _ = private_view.update(cx, |this, cx| {
                this.set_external_controller_cors_private_draft(enabled, cx);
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
        .supporting_text(rust_i18n::t!("settings.external_controller.secret_helper").into_owned())
        .variant(TextFieldVariant::Outlined);

        let gen_view = cx.weak_entity();
        let gen_secret_btn = Button::outlined(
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

        let cors_origins_field = TextField::outlined(
            "settings-ext-ctrl-cors-origins",
            rust_i18n::t!("settings.external_controller.cors_origins_label").into_owned(),
            &inputs.ext_ctrl_cors_origins,
        );

        let apply_view = cx.weak_entity();
        let apply_btn = Button::filled(
            "settings-ext-ctrl-apply",
            rust_i18n::t!("settings.external_controller.apply").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .loading(self.kernel.ext_ctrl_saving)
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_external_controller_form(window, cx);
            });
        });

        card = card
            .child(SwitchGroup::new().row(enable_row).row(cors_private_row))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(12.0))
                    .child(div().w(px(240.0)).max_w_full().child(listen_addr_field))
                    .child(div().flex_1().min_w(px(240.0)).child(cors_origins_field)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_start()
                    .gap(px(10.0))
                    .child(div().flex_1().min_w(px(240.0)).child(secret_field))
                    .child(div().pt(px(8.0)).child(gen_secret_btn)),
            );

        if let Some(err) = self.kernel.ext_ctrl_error.as_ref() {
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
                .gap(px(8.0))
                .child(apply_btn),
        )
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
