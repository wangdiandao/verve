use super::WebDavConfigSheet;
use crate::features::settings::SettingsView;
use crate::features::settings::validators::{
    WebDavTestState, parse_optional_interval_mins, reset_number_input, reset_single_input,
    validate_http_url,
};
use crate::features::settings::webdav_sheet::WebDavHistorySheet;
use crate::shell::SideSheetSpec;
use gpui::{AppContext, Context, SharedString, Window, px};
use verve_core::config::{DEFAULT_WEBDAV_REMOTE_DIR, WebDavConfig};
use verve_ui_kit::format_bytes;

impl SettingsView {
    /// Returns the most recent WebDAV test status.
    pub fn webdav_test_state(&self) -> &WebDavTestState {
        &self.maintenance.webdav_test_state
    }

    /// Returns `true` when any WebDAV form field has unsaved edits.
    pub fn is_webdav_dirty(&self) -> bool {
        self.maintenance.dirty.any_webdav()
    }

    /// Reverts unsaved WebDAV form drafts back to the persisted settings and clears dirty flags.
    pub fn discard_webdav_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.maintenance.clear_dirty();
        self.maintenance.webdav_url_error = None;
        self.maintenance.webdav_interval_error = None;
        let settings = self.store.read(cx).settings().clone();
        let webdav = &settings.local.webdav;
        let interval_val = webdav.auto_sync_interval_mins.unwrap_or(0);
        let interval_str = interval_val.to_string();
        if let Some(inputs) = self.maintenance.inputs.as_ref() {
            reset_single_input(&inputs.webdav_url, &webdav.url, window, cx);
            reset_single_input(&inputs.webdav_username, &webdav.username, window, cx);
            reset_single_input(&inputs.webdav_password, &webdav.password, window, cx);
            reset_single_input(&inputs.webdav_remote_dir, &webdav.remote_dir, window, cx);
            reset_single_input(
                &inputs.webdav_passphrase,
                &webdav.backup_passphrase,
                window,
                cx,
            );
            reset_number_input(&inputs.webdav_interval_mins, &interval_str, window, cx);
        }
        cx.notify();
    }

    /// Opens the scoped `480px` [`WebDavConfigSheet`] drawer.
    pub fn open_webdav_config_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity();
        let view_weak = view.downgrade();
        let shell_guard = self.shell.clone();
        let sheet = cx.new(|cx| WebDavConfigSheet::new(view, cx));
        let spec = SideSheetSpec::new(
            rust_i18n::t!("settings.maintenance.webdav.title").into_owned(),
            sheet.into(),
        )
        .width(px(480.0))
        .before_close(move |window, cx| {
            let dirty = view_weak
                .read_with(cx, |settings, _| settings.is_webdav_dirty())
                .unwrap_or(false);
            if !dirty {
                return true;
            }
            let view_discard = view_weak.clone();
            shell_guard.confirm_discard_unsaved_sheet_with(
                move |window, cx| {
                    let _ = view_discard.update(cx, |settings, cx| {
                        settings.discard_webdav_drafts(window, cx);
                    });
                },
                window,
                cx,
            );
            false
        });
        self.shell.open_sheet(spec, window, cx);
    }

    /// Updates WebDAV URL and passphrase drafts programmatically (used by tests).
    pub fn set_webdav_drafts(
        &mut self,
        url: impl Into<SharedString>,
        passphrase: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let (url_e, phrase_e) = {
            let inputs = self.maintenance.ensure_inputs(&settings, window, cx);
            (inputs.webdav_url.clone(), inputs.webdav_passphrase.clone())
        };
        let url = url.into();
        let passphrase = passphrase.into();
        url_e.update(cx, |state, cx| state.set_value(url, window, cx));
        phrase_e.update(cx, |state, cx| state.set_value(passphrase, window, cx));
        self.maintenance.dirty.webdav_url = true;
        self.maintenance.dirty.webdav_passphrase = true;
        self.maintenance.webdav_url_error = None;
        cx.notify();
    }

    fn collect_webdav_config_from_form(
        &mut self,
        enabled_override: Option<bool>,
        use_proxy_override: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<WebDavConfig> {
        let settings = self.store.read(cx).settings().clone();
        let (url_e, user_e, pass_e, dir_e, phrase_e, int_e) = {
            let inputs = self.maintenance.ensure_inputs(&settings, window, cx);
            (
                inputs.webdav_url.clone(),
                inputs.webdav_username.clone(),
                inputs.webdav_password.clone(),
                inputs.webdav_remote_dir.clone(),
                inputs.webdav_passphrase.clone(),
                inputs.webdav_interval_mins.clone(),
            )
        };

        let enabled = enabled_override.unwrap_or(settings.local.webdav.enabled);
        let use_proxy = use_proxy_override.unwrap_or(settings.local.webdav.use_proxy);
        let url_raw = url_e.read(cx).value().trim().to_owned();
        if (!url_raw.is_empty() || enabled) && validate_http_url(&url_raw).is_none() {
            self.maintenance.webdav_url_error =
                Some(rust_i18n::t!("settings.maintenance.webdav.url_invalid").into_owned());
            cx.notify();
            return None;
        }

        let interval_raw = int_e.read(cx).text(cx);
        let Ok(auto_sync_interval_mins) = parse_optional_interval_mins(interval_raw.as_ref())
        else {
            self.maintenance.webdav_interval_error =
                Some(rust_i18n::t!("settings.maintenance.webdav.interval_invalid").into_owned());
            cx.notify();
            return None;
        };

        let remote_dir = {
            let trimmed = dir_e.read(cx).value().trim().to_owned();
            if trimmed.is_empty() {
                DEFAULT_WEBDAV_REMOTE_DIR.to_owned()
            } else {
                trimmed
            }
        };

        self.maintenance.webdav_url_error = None;
        self.maintenance.webdav_interval_error = None;

        Some(WebDavConfig {
            enabled,
            url: url_raw,
            username: user_e.read(cx).value().trim().to_owned(),
            password: pass_e.read(cx).value().to_string(),
            remote_dir,
            backup_passphrase: phrase_e.read(cx).value().to_string(),
            auto_sync_interval_mins,
            use_proxy,
        })
    }

    /// Toggles scheduled WebDAV auto-sync and validates/persists the current WebDAV form.
    pub fn toggle_webdav_enabled(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(cfg) = self.collect_webdav_config_from_form(Some(enabled), None, window, cx)
        else {
            return false;
        };
        self.maintenance.clear_dirty();
        self.commands.update_webdav_settings(cfg);
        cx.notify();
        true
    }

    /// Toggles whether WebDAV backup requests route through Verve's local proxy.
    pub fn toggle_webdav_use_proxy(
        &mut self,
        use_proxy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(cfg) = self.collect_webdav_config_from_form(None, Some(use_proxy), window, cx)
        else {
            return false;
        };
        self.maintenance.clear_dirty();
        self.commands.update_webdav_settings(cfg);
        cx.notify();
        true
    }

    /// Validates and persists the WebDAV configuration form into `local.toml`.
    pub fn save_webdav_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.maintenance.webdav_saving {
            return false;
        }
        let Some(cfg) = self.collect_webdav_config_from_form(None, None, window, cx) else {
            return false;
        };
        self.maintenance.clear_dirty();
        self.maintenance.webdav_saving = true;
        // Confirm only after the configuration was actually persisted.
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_update_webdav_settings(cfg).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.maintenance.webdav_saving = false;
                        match res {
                            Ok(()) => this
                                .commands
                                .notify_info(rust_i18n::t!("settings.saved_toast").into_owned()),
                            Err(err) => this.commands.notify_core_error(&err),
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        cx.notify();
        true
    }

    /// Tests connectivity against the current WebDAV form configuration.
    pub fn test_webdav_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.maintenance.webdav_testing {
            return false;
        }
        let Some(cfg) = self.collect_webdav_config_from_form(None, None, window, cx) else {
            return false;
        };
        if cfg.url.is_empty() {
            self.maintenance.webdav_url_error =
                Some(rust_i18n::t!("settings.maintenance.webdav.url_invalid").into_owned());
            cx.notify();
            return false;
        }

        self.maintenance.webdav_testing = true;
        self.maintenance.webdav_test_state = WebDavTestState::Idle;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_test_webdav_connection(cfg).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.maintenance.webdav_testing = false;
                        match res {
                            Ok(()) => {
                                this.maintenance.webdav_test_state = WebDavTestState::Ok;
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.maintenance.webdav.test_ok_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.maintenance.webdav_test_state =
                                    WebDavTestState::Failed(crate::i18n::localize_core_error(&err));
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Saves WebDAV settings and immediately uploads an encrypted snapshot.
    pub fn backup_webdav_now(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.maintenance.webdav_backing_up {
            return false;
        }
        let Some(cfg) = self.collect_webdav_config_from_form(None, None, window, cx) else {
            return false;
        };
        let passphrase = cfg.backup_passphrase.clone();
        self.maintenance.clear_dirty();
        self.maintenance.webdav_backing_up = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                if let Err(err) = commands.request_update_webdav_settings(cfg).await {
                    let _ = cx.update(|_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.maintenance.webdav_backing_up = false;
                            this.commands.notify_core_error(&err);
                            cx.notify();
                        });
                    });
                    return;
                }
                let res = commands
                    .request_webdav_backup_now((!passphrase.is_empty()).then_some(passphrase))
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.maintenance.webdav_backing_up = false;
                        match res {
                            Ok(meta) => {
                                let size = format_bytes(meta.size_bytes);
                                this.commands.notify_info(
                                    rust_i18n::t!(
                                        "settings.maintenance.webdav.backup_ok_toast",
                                        id = meta.id.as_str(),
                                        size = size.as_str()
                                    )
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

    /// Opens the scoped 480px [`WebDavHistorySheet`] side sheet listing remote snapshots.
    pub fn open_webdav_history_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let commands = self.commands.clone();
        let shell = self.shell.clone();
        let sheet = cx.new(|cx| WebDavHistorySheet::new(store, commands, shell, window, cx));
        let spec = SideSheetSpec::new(
            rust_i18n::t!("settings.maintenance.webdav.history_title").into_owned(),
            sheet.into(),
        )
        .width(px(480.0));
        self.shell.open_sheet(spec, window, cx);
    }
}
