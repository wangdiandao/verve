use crate::features::settings::validators::WebDavTestState;
use crate::features::settings::{
    SettingsView, editorial_number_input, editorial_secure_field, editorial_text_field,
    setting_content_item, setting_switch_tile, tonal_banner, validation_error_pill,
};
use crate::shell::nav::symbol_icon;
use gpui::{
    Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, Styled, Subscription,
    Window, div, px,
};
use gpui_material::{Button, ControlSize, ListSection, SemanticTone};
use gpui_material_symbols::Symbol;
use verve_core::{WebDavSyncOutcome, WebDavSyncStatus};
use verve_ui_kit::{
    SheetBody, SheetFooter, TonalPill, TonalPillTone, format_unix_datetime, theme_tokens,
};

fn format_webdav_sync_banner(status: &WebDavSyncStatus) -> (SemanticTone, String) {
    match status.outcome {
        WebDavSyncOutcome::Uploaded => (
            SemanticTone::Success,
            rust_i18n::t!(
                "settings.maintenance.webdav.sync_status_uploaded",
                time = format_unix_datetime(status.at_unix_secs)
            )
            .into_owned(),
        ),
        WebDavSyncOutcome::SkippedUnchanged => {
            let mut summary = rust_i18n::t!(
                "settings.maintenance.webdav.sync_status_unchanged",
                time = format_unix_datetime(status.at_unix_secs)
            )
            .into_owned();
            if let Some(last_ok) = status.last_success_unix_secs {
                summary.push_str(" · ");
                summary.push_str(&rust_i18n::t!(
                    "settings.maintenance.webdav.sync_last_uploaded",
                    time = format_unix_datetime(last_ok)
                ));
            }
            (SemanticTone::Info, summary)
        }
        WebDavSyncOutcome::Failed => {
            let mut text = status.error_redacted.as_deref().map_or_else(
                || rust_i18n::t!("settings.maintenance.webdav.sync_status_failed").into_owned(),
                crate::i18n::localize_webdav_sync_error,
            );
            if let Some(next_retry) = status.next_retry_at_unix_secs {
                text.push_str(" · ");
                text.push_str(&rust_i18n::t!(
                    "settings.maintenance.webdav.sync_next_retry",
                    time = format_unix_datetime(next_retry)
                ));
            }
            (SemanticTone::Danger, text)
        }
    }
}

/// Scoped `480px` side sheet for configuring WebDAV cloud sync credentials and testing.
pub struct WebDavConfigSheet {
    settings_view: Entity<SettingsView>,
    _sub: Subscription,
}

impl WebDavConfigSheet {
    pub(super) fn new(settings_view: Entity<SettingsView>, cx: &mut Context<Self>) -> Self {
        let sub = cx.observe(&settings_view, |_, _, cx| cx.notify());
        Self {
            settings_view,
            _sub: sub,
        }
    }
}

impl Render for WebDavConfigSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let (
            webdav_enabled,
            webdav_use_proxy,
            url_e,
            user_e,
            pass_e,
            dir_e,
            phrase_e,
            int_e,
            url_err,
            int_err,
            testing,
            backing_up,
            test_state,
            sync_status,
        ) = self.settings_view.update(cx, |v, cx| {
            let settings = v.store.read(cx).settings().clone();
            let runtime = v.store.read(cx).runtime().clone();
            let inputs = v.maintenance.ensure_inputs(&settings, window, cx);
            (
                settings.local.webdav.enabled,
                settings.local.webdav.use_proxy,
                inputs.webdav_url.clone(),
                inputs.webdav_username.clone(),
                inputs.webdav_password.clone(),
                inputs.webdav_remote_dir.clone(),
                inputs.webdav_passphrase.clone(),
                inputs.webdav_interval_mins.clone(),
                v.maintenance.webdav_url_error.clone(),
                v.maintenance.webdav_interval_error.clone(),
                v.maintenance.webdav_testing,
                v.maintenance.webdav_backing_up || runtime.webdav_backing_up,
                v.maintenance.webdav_test_state.clone(),
                runtime.webdav_sync_status.clone(),
            )
        });

        let enable_view = self.settings_view.clone();
        let enable_row = setting_switch_tile(
            "settings-webdav-enabled",
            rust_i18n::t!("settings.maintenance.webdav.enabled").into_owned(),
            webdav_enabled,
            false,
            &tokens,
            move |enabled, window, cx| {
                enable_view.update(cx, |this, cx| {
                    this.toggle_webdav_enabled(enabled, window, cx);
                });
            },
        );

        let proxy_view = self.settings_view.clone();
        let use_proxy_row = setting_switch_tile(
            "settings-webdav-use-proxy",
            rust_i18n::t!("settings.maintenance.webdav.use_proxy").into_owned(),
            webdav_use_proxy,
            false,
            &tokens,
            move |use_proxy, window, cx| {
                proxy_view.update(cx, |this, cx| {
                    this.toggle_webdav_use_proxy(use_proxy, window, cx);
                });
            },
        );

        let url_field = editorial_text_field(
            "settings-webdav-url",
            rust_i18n::t!("settings.maintenance.webdav.url_label").into_owned(),
            &url_e,
            &tokens,
        )
        .invalid(url_err.is_some());

        let user_field = editorial_text_field(
            "settings-webdav-username",
            rust_i18n::t!("settings.maintenance.webdav.username_label").into_owned(),
            &user_e,
            &tokens,
        );
        let password_field = editorial_secure_field(
            "settings-webdav-password",
            rust_i18n::t!("settings.maintenance.webdav.password_label").into_owned(),
            &pass_e,
            &tokens,
        );
        let remote_dir_field = editorial_text_field(
            "settings-webdav-remote-dir",
            rust_i18n::t!("settings.maintenance.webdav.remote_dir_label").into_owned(),
            &dir_e,
            &tokens,
        );
        let passphrase_field = editorial_secure_field(
            "settings-webdav-passphrase",
            rust_i18n::t!("settings.maintenance.webdav.passphrase_label").into_owned(),
            &phrase_e,
            &tokens,
        );

        let interval_field = editorial_number_input(
            "settings-webdav-interval",
            rust_i18n::t!("settings.maintenance.webdav.interval_label").into_owned(),
            &int_e,
            &tokens,
        )
        .placeholder(rust_i18n::t!("settings.maintenance.webdav.interval_placeholder").into_owned())
        .invalid(int_err.is_some());

        let test_view = self.settings_view.clone();
        let test_btn = Button::tonal(
            "settings-webdav-test",
            rust_i18n::t!("settings.maintenance.webdav.test_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::SYNC))
        .loading(testing)
        .on_activate(move |window, cx| {
            test_view.update(cx, |this, cx| {
                this.test_webdav_connection(window, cx);
            });
        });

        let backup_view = self.settings_view.clone();
        let backup_btn = Button::tonal(
            "settings-webdav-backup-now",
            rust_i18n::t!("settings.maintenance.webdav.backup_now_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::UPLOAD_FILE))
        .loading(backing_up)
        .on_activate(move |window, cx| {
            backup_view.update(cx, |this, cx| {
                this.backup_webdav_now(window, cx);
            });
        });

        let save_view = self.settings_view.clone();
        let save_btn = Button::filled(
            "settings-webdav-save",
            rust_i18n::t!("settings.maintenance.webdav.save_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::SAVE))
        .on_activate(move |window, cx| {
            save_view.update(cx, |this, cx| {
                this.save_webdav_form(window, cx);
            });
        });

        let mut url_content = div().w_full().flex().flex_col().child(url_field);
        if let Some(err) = url_err {
            url_content = url_content.child(div().pt(px(8.0)).child(validation_error_pill(err)));
        }

        let mut interval_content = div().w_full().flex().flex_col().child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(div().flex_1().min_w_0().child(interval_field))
                .child(TonalPill::new("min").tone(TonalPillTone::Secondary)),
        );
        if let Some(err) = int_err {
            interval_content =
                interval_content.child(div().pt(px(8.0)).child(validation_error_pill(err)));
        }

        let form_list = ListSection::segmented("settings-webdav-form-list")
            .item(enable_row)
            .item(use_proxy_row)
            .item(setting_content_item(
                "settings-webdav-url-row",
                rust_i18n::t!("settings.maintenance.webdav.url_label").into_owned(),
                url_content,
                &tokens,
            ))
            .item(setting_content_item(
                "settings-webdav-credentials-row",
                rust_i18n::t!("settings.maintenance.webdav.username_label").into_owned(),
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(10.0))
                    .child(div().flex_1().min_w(px(180.0)).child(user_field))
                    .child(div().flex_1().min_w(px(180.0)).child(password_field)),
                &tokens,
            ))
            .item(setting_content_item(
                "settings-webdav-vault-row",
                rust_i18n::t!("settings.maintenance.webdav.remote_dir_label").into_owned(),
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(10.0))
                    .child(div().flex_1().min_w(px(180.0)).child(remote_dir_field))
                    .child(div().flex_1().min_w(px(180.0)).child(passphrase_field)),
                &tokens,
            ))
            .item(setting_content_item(
                "settings-webdav-interval-row",
                rust_i18n::t!("settings.maintenance.webdav.interval_label").into_owned(),
                interval_content,
                &tokens,
            ));

        let mut body = SheetBody::new();
        if let WebDavTestState::Failed(msg) = test_state {
            body = body.child(
                tonal_banner("settings-webdav-test-error", msg, SemanticTone::Danger)
                    .icon(symbol_icon(Symbol::ERROR)),
            );
        } else if let Some(ref status) = sync_status {
            let (tone, message) = format_webdav_sync_banner(status);
            let banner_id = match status.outcome {
                WebDavSyncOutcome::Failed => "settings-webdav-sync-error",
                WebDavSyncOutcome::Uploaded | WebDavSyncOutcome::SkippedUnchanged => {
                    "settings-webdav-sync-summary"
                }
            };
            let icon = match status.outcome {
                WebDavSyncOutcome::Failed => Symbol::ERROR,
                WebDavSyncOutcome::Uploaded => Symbol::CLOUD_DONE,
                WebDavSyncOutcome::SkippedUnchanged => Symbol::CHECK_CIRCLE,
            };
            body = body.child(tonal_banner(banner_id, message, tone).icon(symbol_icon(icon)));
        }
        body = body.child(form_list);

        div()
            .id("settings-webdav-config-sheet")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(body)
            .child(
                SheetFooter::new()
                    .child(test_btn)
                    .child(backup_btn)
                    .child(save_btn),
            )
    }
}
