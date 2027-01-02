//! Kernel & Overrides settings category: scoped form state, log level, unified delay,
//! progressive-disclosure DNS override (collapsed when disabled), GeoData & runtime actions,
//! and collapsed-by-default External TCP Controller.

mod behavior;
mod binary;
mod compatibility;
mod controller;
mod dns;
mod panel;
mod runtime;

use super::SettingsView;
use super::edits::{on_number_change, on_text_change};
use super::validators::{
    format_hosts_entries, format_list_entries, reset_multiline_input, reset_number_input,
    reset_single_input, sync_multiline_input, sync_number_input, sync_single_input,
};
use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Styled,
    Subscription, Window, div, px,
};
use gpui_material::{NumberInputState, TextAreaState, TextFieldState};
use verve_core::config::{
    ExternalControllerConfig, MAX_DELAY_TEST_TIMEOUT_MS, MIN_DELAY_TEST_TIMEOUT_MS,
};
use verve_core::{Revision, SettingsSlice};

#[derive(Debug, Default)]
struct KernelDirty {
    mihomo_binary_path: bool,
    delay_test_url: bool,
    delay_test_timeout_ms: bool,
    dns_fake_ip_range: bool,
    dns_fake_ip_filter: bool,
    dns_default_nameserver: bool,
    dns_nameserver: bool,
    dns_direct_nameserver: bool,
    dns_fallback: bool,
    dns_hosts: bool,
    ext_ctrl_enabled: bool,
    ext_ctrl_listen_addr: bool,
    ext_ctrl_secret: bool,
    ext_ctrl_cors_origins: bool,
    ext_ctrl_cors_private_network: bool,
}

impl KernelDirty {
    const fn any_behavior(&self) -> bool {
        self.delay_test_url || self.delay_test_timeout_ms
    }

    const fn any_dns(&self) -> bool {
        self.dns_fake_ip_range
            || self.dns_fake_ip_filter
            || self.dns_default_nameserver
            || self.dns_nameserver
            || self.dns_direct_nameserver
            || self.dns_fallback
            || self.dns_hosts
    }

    const fn any_ext_ctrl(&self) -> bool {
        self.ext_ctrl_enabled
            || self.ext_ctrl_listen_addr
            || self.ext_ctrl_secret
            || self.ext_ctrl_cors_origins
            || self.ext_ctrl_cors_private_network
    }

    const fn any(&self) -> bool {
        self.mihomo_binary_path || self.any_behavior() || self.any_dns() || self.any_ext_ctrl()
    }
}

struct KernelInputs {
    mihomo_binary_path: Entity<TextFieldState>,
    delay_test_url: Entity<TextFieldState>,
    delay_test_timeout_ms: Entity<NumberInputState>,
    dns_fake_ip_range: Entity<TextFieldState>,
    dns_fake_ip_filter: Entity<TextFieldState>,
    dns_default_nameserver: Entity<TextFieldState>,
    dns_nameserver: Entity<TextFieldState>,
    dns_direct_nameserver: Entity<TextFieldState>,
    dns_fallback: Entity<TextFieldState>,
    dns_hosts: Entity<TextAreaState>,
    ext_ctrl_listen_addr: Entity<TextFieldState>,
    ext_ctrl_secret: Entity<TextFieldState>,
    ext_ctrl_cors_origins: Entity<TextFieldState>,
    _subs: Vec<Subscription>,
}

/// Scoped form state for the Kernel & Overrides settings category.
#[derive(Default)]
pub(super) struct KernelSectionState {
    inputs: Option<KernelInputs>,
    dirty: KernelDirty,
    binary_path_error: Option<String>,
    compatibility: Option<verve_core::kernel_compatibility::Report>,
    checking: bool,
    binary_path_saving: bool,
    delay_url_error: Option<String>,
    delay_timeout_error: Option<String>,
    kernel_apply_error: Option<String>,
    kernel_saving: bool,
    dns_apply_error: Option<String>,
    dns_saving: bool,
    geodata_updating: bool,
    kernel_power_busy: bool,
    kernel_restarting: bool,
    external_controller_expanded: bool,
    ext_ctrl_enabled_draft: bool,
    ext_ctrl_cors_private_draft: bool,
    ext_ctrl_error: Option<String>,
    ext_ctrl_saving: bool,
    synced_revision: Revision,
    synced_locale: String,
}

impl KernelSectionState {
    pub(super) const fn draft_status(&self) -> super::edits::DraftStatus {
        super::edits::DraftStatus {
            dirty: self.dirty.any(),
            saving: self.binary_path_saving
                || self.checking
                || self.kernel_saving
                || self.dns_saving
                || self.ext_ctrl_saving,
        }
    }

    fn is_kernel_lifecycle_busy(&self) -> bool {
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

    fn ensure_inputs(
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
                on_text_change(cx, &mihomo_binary_path, |this| {
                    this.kernel.dirty.mihomo_binary_path = true;
                    this.kernel.compatibility = None;
                    this.kernel.binary_path_error = None;
                }),
                on_text_change(cx, &delay_test_url, |this| {
                    this.kernel.dirty.delay_test_url = true;
                    this.kernel.delay_url_error = None;
                }),
                on_number_change(cx, &delay_test_timeout_ms, |this| {
                    this.kernel.dirty.delay_test_timeout_ms = true;
                    this.kernel.delay_timeout_error = None;
                }),
                on_text_change(cx, &dns_fake_ip_range, |this| {
                    this.kernel.dirty.dns_fake_ip_range = true;
                }),
                on_text_change(cx, &dns_fake_ip_filter, |this| {
                    this.kernel.dirty.dns_fake_ip_filter = true;
                }),
                on_text_change(cx, &dns_default_nameserver, |this| {
                    this.kernel.dirty.dns_default_nameserver = true;
                }),
                on_text_change(cx, &dns_nameserver, |this| {
                    this.kernel.dirty.dns_nameserver = true;
                }),
                on_text_change(cx, &dns_direct_nameserver, |this| {
                    this.kernel.dirty.dns_direct_nameserver = true;
                }),
                on_text_change(cx, &dns_fallback, |this| {
                    this.kernel.dirty.dns_fallback = true;
                }),
                on_text_change(cx, &dns_hosts, |this| {
                    this.kernel.dirty.dns_hosts = true;
                }),
                on_text_change(cx, &ext_ctrl_listen_addr, |this| {
                    this.kernel.dirty.ext_ctrl_listen_addr = true;
                    this.kernel.ext_ctrl_error = None;
                }),
                on_text_change(cx, &ext_ctrl_secret, |this| {
                    this.kernel.dirty.ext_ctrl_secret = true;
                    this.kernel.ext_ctrl_error = None;
                }),
                on_text_change(cx, &ext_ctrl_cors_origins, |this| {
                    this.kernel.dirty.ext_ctrl_cors_origins = true;
                    this.kernel.ext_ctrl_error = None;
                }),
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
    /// Returns `true` while a Start / Stop / Restart Kernel operation is in flight.
    #[must_use]
    pub fn is_kernel_lifecycle_busy(&self) -> bool {
        self.kernel.is_kernel_lifecycle_busy()
    }

    /// Reverts unsaved Kernel, DNS, and External Controller drafts back to persisted settings.
    pub fn discard_kernel_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.kernel.clear_dirty();
        self.kernel.compatibility = None;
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
            if self.kernel.binary_path_error.is_some() || self.kernel.checking {
                return false;
            }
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
}
