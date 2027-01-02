use crate::features::settings::validators::{validate_delay_timeout_ms, validate_http_url};
use crate::features::settings::{
    Field, SettingsView, editorial_list_section, editorial_number_input, editorial_text_field,
    setting_choice_tile, setting_content_item, setting_switch_tile, tonal_banner,
    validation_error_pill,
};
use crate::shell::nav::symbol_icon;
use gpui::{Context, IntoElement, ParentElement, SharedString, Styled, Window, div, px};
use gpui_material::{Button, ChoiceOption, ControlSize, ListSection, SemanticTone};
use gpui_material_symbols::Symbol;
use verve_core::SettingsSlice;
use verve_core::config::{DEFAULT_DELAY_TEST_TIMEOUT_MS, DEFAULT_DELAY_TEST_URL};
use verve_ui_kit::{TonalPill, TonalPillTone, theme_tokens};

impl SettingsView {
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

    pub(super) fn render_kernel_behavior_card(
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

        let mut probe_content = div().w_full().flex().flex_col().child(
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
                        .child(self.target(Field::DelayUrl, delay_url_field)),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .w(px(184.0))
                                .max_w_full()
                                .child(self.target(Field::DelayTimeout, delay_timeout_field)),
                        )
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
            .item(self.target_choice(Field::LogLevel, log_level_tile))
            .item(self.target_switch(Field::UnifiedDelay, unified_delay_row))
            .item(self.target_switch(Field::TcpConcurrent, tcp_concurrent_row))
            .item(self.target_choice(Field::Sniffer, sniffer_mode_tile))
            .item(self.target_choice(Field::FindProcess, find_process_mode_tile))
            .item(self.target_switch(Field::AutoClose, auto_close_row))
            .item(probe_row)
            .item(action_row);

        editorial_list_section(
            rust_i18n::t!("settings.kernel.title").into_owned(),
            None,
            section,
        )
        .into_any_element()
    }
}
