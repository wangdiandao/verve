//! Data & Maintenance settings category: local encrypted backup/restore, WebDAV sync
//! and snapshot history, automatic log retention & cleanup, application directories,
//! update checks, and reset to default settings.

use gpui::{Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Styled, div, px};
use gpui_material::{
    Banner, Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, SemanticTone, SwitchTile,
    TextField, TextFieldVariant,
};
use gpui_material_symbols::Symbol;
use verve_ui_kit::{HealthIndicator, KernelHealthState, SectionCard, theme_tokens};

use super::{AppDirKind, SettingsView, WebDavTestState, open_path_or_url_in_os};
use crate::shell::nav::symbol_icon;

const LOG_RETENTION_PRESETS: [u32; 5] = [0, 3, 7, 14, 30];

impl SettingsView {
    pub(super) fn render_maintenance_category(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("settings-category-maintenance")
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(self.render_local_backup_card(cx))
            .child(self.render_webdav_card(cx))
            .child(self.render_logs_and_directories_card(cx))
            .child(self.render_diagnostics_card(cx))
            .child(self.render_updates_and_reset_card(cx))
    }

    fn render_local_backup_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let inputs = self
            .inputs
            .as_ref()
            .expect("settings inputs must be initialized before render");

        let mut pass_field = TextField::secure(
            "settings-local-backup-passphrase",
            rust_i18n::t!("settings.maintenance.local_backup.passphrase_label").into_owned(),
            &inputs.local_backup_passphrase,
        )
        .variant(TextFieldVariant::Outlined);
        if let Some(err) = self.local_backup_passphrase_error.as_ref() {
            pass_field = pass_field.error(err.clone());
        }

        let mut path_field = TextField::outlined(
            "settings-local-backup-path",
            rust_i18n::t!("settings.maintenance.local_backup.path_label").into_owned(),
            &inputs.local_backup_path,
        );
        if let Some(err) = self.local_backup_path_error.as_ref() {
            path_field = path_field.error(err.clone());
        }

        let browse_view = cx.weak_entity();
        let browse_btn = Button::outlined(
            "settings-local-backup-browse",
            rust_i18n::t!("settings.maintenance.local_backup.browse_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::FOLDER_OPEN))
        .on_activate(move |window, cx| {
            let _ = browse_view.update(cx, |this, cx| {
                this.browse_local_backup_file(window, cx);
            });
        });

        let export_view = cx.weak_entity();
        let export_btn = Button::filled(
            "settings-local-backup-export",
            rust_i18n::t!("settings.maintenance.local_backup.export_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::DOWNLOAD))
        .loading(self.local_backup_busy)
        .on_activate(move |window, cx| {
            let _ = export_view.update(cx, |this, cx| {
                this.export_local_backup(window, cx);
            });
        });

        let restore_view = cx.weak_entity();
        let restore_btn = Button::outlined(
            "settings-local-backup-restore",
            rust_i18n::t!("settings.maintenance.local_backup.restore_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::UPLOAD_FILE))
        .disabled(self.local_backup_busy)
        .on_activate(move |window, cx| {
            let _ = restore_view.update(cx, |this, cx| {
                this.request_restore_local_backup(window, cx);
            });
        });

        SectionCard::new()
            .title(rust_i18n::t!("settings.maintenance.local_backup.title").into_owned())
            .child(div().w(px(360.0)).max_w_full().child(pass_field))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_start()
                    .gap(px(10.0))
                    .child(div().flex_1().min_w(px(260.0)).child(path_field))
                    .child(div().pt(px(6.0)).child(browse_btn)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.0))
                    .child(export_btn)
                    .child(restore_btn),
            )
    }

    fn render_webdav_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let webdav = self.store.read(cx).settings().local.webdav.clone();
        let inputs = self
            .inputs
            .as_ref()
            .expect("settings inputs must be initialized before render");

        let enable_view = cx.weak_entity();
        let enable_switch = SwitchTile::new(
            "settings-webdav-enabled",
            rust_i18n::t!("settings.maintenance.webdav.enabled").into_owned(),
            webdav.enabled,
        )
        .on_change(move |enabled, window, cx| {
            let _ = enable_view.update(cx, |this, cx| {
                this.toggle_webdav_enabled(enabled, window, cx);
            });
        });

        let mut url_field = TextField::outlined(
            "settings-webdav-url",
            rust_i18n::t!("settings.maintenance.webdav.url_label").into_owned(),
            &inputs.webdav_url,
        );
        if let Some(err) = self.webdav_url_error.as_ref() {
            url_field = url_field.error(err.clone());
        }

        let user_field = TextField::outlined(
            "settings-webdav-username",
            rust_i18n::t!("settings.maintenance.webdav.username_label").into_owned(),
            &inputs.webdav_username,
        );

        let password_field = TextField::secure(
            "settings-webdav-password",
            rust_i18n::t!("settings.maintenance.webdav.password_label").into_owned(),
            &inputs.webdav_password,
        )
        .variant(TextFieldVariant::Outlined);

        let remote_dir_field = TextField::outlined(
            "settings-webdav-remote-dir",
            rust_i18n::t!("settings.maintenance.webdav.remote_dir_label").into_owned(),
            &inputs.webdav_remote_dir,
        );

        let passphrase_field = TextField::secure(
            "settings-webdav-passphrase",
            rust_i18n::t!("settings.maintenance.webdav.passphrase_label").into_owned(),
            &inputs.webdav_passphrase,
        )
        .variant(TextFieldVariant::Outlined);

        let mut interval_field = TextField::outlined(
            "settings-webdav-interval",
            rust_i18n::t!("settings.maintenance.webdav.interval_label").into_owned(),
            &inputs.webdav_interval_mins,
        );
        if let Some(err) = self.webdav_interval_error.as_ref() {
            interval_field = interval_field.error(err.clone());
        }

        let save_view = cx.weak_entity();
        let save_btn = Button::filled(
            "settings-webdav-save",
            rust_i18n::t!("settings.maintenance.webdav.save_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::SAVE))
        .on_activate(move |window, cx| {
            let _ = save_view.update(cx, |this, cx| {
                this.save_webdav_form(window, cx);
            });
        });

        let test_view = cx.weak_entity();
        let test_btn = Button::outlined(
            "settings-webdav-test",
            rust_i18n::t!("settings.maintenance.webdav.test_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::SYNC))
        .loading(self.webdav_testing)
        .on_activate(move |window, cx| {
            let _ = test_view.update(cx, |this, cx| {
                this.test_webdav_connection(window, cx);
            });
        });

        let backup_view = cx.weak_entity();
        let backup_btn = Button::tonal(
            "settings-webdav-backup-now",
            rust_i18n::t!("settings.maintenance.webdav.backup_now_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::UPLOAD_FILE))
        .loading(self.webdav_backing_up)
        .on_activate(move |window, cx| {
            let _ = backup_view.update(cx, |this, cx| {
                this.backup_webdav_now(window, cx);
            });
        });

        let history_view = cx.weak_entity();
        let history_btn = Button::outlined(
            "settings-webdav-history",
            rust_i18n::t!("settings.maintenance.webdav.history_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::CLOUD_DOWNLOAD))
        .on_activate(move |window, cx| {
            let _ = history_view.update(cx, |this, cx| {
                this.open_webdav_history_sheet(window, cx);
            });
        });

        let mut card = SectionCard::new()
            .title(rust_i18n::t!("settings.maintenance.webdav.title").into_owned());

        match &self.webdav_test_state {
            WebDavTestState::Ok => {
                card = card
                    .header_trailing(HealthIndicator::new(KernelHealthState::Running).label(
                        rust_i18n::t!("settings.maintenance.webdav.status_ok").into_owned(),
                    ));
            }
            WebDavTestState::Failed(_) => {
                card = card.header_trailing(HealthIndicator::new(KernelHealthState::Fault).label(
                    rust_i18n::t!("settings.maintenance.webdav.status_failed").into_owned(),
                ));
            }
            WebDavTestState::Idle => {}
        }

        if let WebDavTestState::Failed(msg) = &self.webdav_test_state {
            card = card.child(
                Banner::new("settings-webdav-test-error", msg.clone()).tone(SemanticTone::Danger),
            );
        }

        card.child(enable_switch)
            .child(url_field)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(12.0))
                    .child(div().flex_1().min_w(px(220.0)).child(user_field))
                    .child(div().flex_1().min_w(px(220.0)).child(password_field)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(12.0))
                    .child(div().flex_1().min_w(px(220.0)).child(remote_dir_field))
                    .child(div().flex_1().min_w(px(220.0)).child(passphrase_field)),
            )
            .child(div().w(px(260.0)).max_w_full().child(interval_field))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.0))
                    .child(save_btn)
                    .child(test_btn)
                    .child(backup_btn)
                    .child(history_btn),
            )
    }

    fn render_logs_and_directories_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let retention_days = self.store.read(cx).settings().syncable.log_retention_days;
        let selected_preset = LOG_RETENTION_PRESETS
            .iter()
            .copied()
            .find(|&d| d == retention_days)
            .unwrap_or(7)
            .to_string();

        let retention_view = cx.weak_entity();
        let retention_selector = ButtonGroup::connected(
            "settings-log-retention",
            rust_i18n::t!("settings.maintenance.logs_dirs.retention_label").into_owned(),
            LOG_RETENTION_PRESETS
                .iter()
                .map(|&days| {
                    let label = if days == 0 {
                        rust_i18n::t!("settings.maintenance.logs_dirs.retention_off").into_owned()
                    } else {
                        rust_i18n::t!("settings.maintenance.logs_dirs.retention_days", days = days)
                            .into_owned()
                    };
                    ButtonGroupItem::new(days.to_string(), label)
                })
                .collect::<Vec<_>>(),
        )
        .selection(
            ButtonGroupSelection::SingleRequired,
            [selected_preset.into()],
        )
        .on_change(move |selected, window, cx| {
            if let Some(first) = selected.first()
                && let Ok(days) = first.parse::<u32>()
            {
                let _ = retention_view.update(cx, |this, cx| {
                    this.apply_log_retention_days(days, window, cx);
                });
            }
        });

        let cleanup_view = cx.weak_entity();
        let cleanup_btn = Button::tonal(
            "settings-cleanup-logs-now",
            rust_i18n::t!("settings.maintenance.logs_dirs.cleanup_now_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::DELETE_SWEEP))
        .on_activate(move |window, cx| {
            let _ = cleanup_view.update(cx, |this, cx| {
                this.cleanup_logs_now(window, cx);
            });
        });

        let data_view = cx.weak_entity();
        let open_data_btn = Button::outlined(
            "settings-open-data-dir",
            rust_i18n::t!("settings.maintenance.logs_dirs.open_data_dir").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::FOLDER_OPEN))
        .on_activate(move |window, cx| {
            let _ = data_view.update(cx, |this, cx| {
                this.open_app_directory(AppDirKind::Data, window, cx);
            });
        });

        let logs_view = cx.weak_entity();
        let open_logs_btn = Button::outlined(
            "settings-open-logs-dir",
            rust_i18n::t!("settings.maintenance.logs_dirs.open_logs_dir").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::FOLDER_OPEN))
        .on_activate(move |window, cx| {
            let _ = logs_view.update(cx, |this, cx| {
                this.open_app_directory(AppDirKind::Logs, window, cx);
            });
        });

        let runtime_view = cx.weak_entity();
        let open_runtime_btn = Button::outlined(
            "settings-open-runtime-dir",
            rust_i18n::t!("settings.maintenance.logs_dirs.open_runtime_dir").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::FOLDER_OPEN))
        .on_activate(move |window, cx| {
            let _ = runtime_view.update(cx, |this, cx| {
                this.open_app_directory(AppDirKind::Runtime, window, cx);
            });
        });

        SectionCard::new()
            .title(rust_i18n::t!("settings.maintenance.logs_dirs.title").into_owned())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_surface_variant)
                            .child(
                                rust_i18n::t!("settings.maintenance.logs_dirs.retention_label")
                                    .into_owned(),
                            ),
                    )
                    .child(retention_selector),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.0))
                    .child(cleanup_btn)
                    .child(open_data_btn)
                    .child(open_logs_btn)
                    .child(open_runtime_btn),
            )
    }

    fn render_diagnostics_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let preview_view = cx.weak_entity();
        let preview_btn = Button::tonal(
            "settings-diagnostics-preview",
            rust_i18n::t!("settings.maintenance.diagnostics.preview_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::DESCRIPTION))
        .on_activate(move |window, cx| {
            let _ = preview_view.update(cx, |this, cx| {
                let _ = this.open_diagnostic_preview_sheet(window, cx);
            });
        });

        let export_view = cx.weak_entity();
        let export_btn = Button::outlined(
            "settings-diagnostics-export",
            rust_i18n::t!("settings.maintenance.diagnostics.export_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::DOWNLOAD))
        .loading(self.diagnostics_exporting)
        .on_activate(move |window, cx| {
            let _ = export_view.update(cx, |this, cx| {
                this.export_diagnostic_bundle(window, cx);
            });
        });

        SectionCard::new()
            .title(rust_i18n::t!("settings.maintenance.diagnostics.title").into_owned())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.0))
                    .child(preview_btn)
                    .child(export_btn),
            )
    }

    fn render_updates_and_reset_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let version_badge = div()
            .px(px(10.0))
            .py(px(4.0))
            .rounded_full()
            .bg(tokens.secondary_container)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(tokens.on_secondary_container)
            .child(
                rust_i18n::t!(
                    "settings.maintenance.updates_reset.current_version",
                    version = env!("CARGO_PKG_VERSION")
                )
                .into_owned(),
            );

        let check_view = cx.weak_entity();
        let check_btn = Button::tonal(
            "settings-check-updates",
            rust_i18n::t!("settings.maintenance.updates_reset.check_updates_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::REFRESH))
        .loading(self.checking_updates)
        .on_activate(move |window, cx| {
            let _ = check_view.update(cx, |this, cx| {
                this.check_for_updates(window, cx);
            });
        });

        let reset_view = cx.weak_entity();
        let reset_btn = Button::outlined(
            "settings-reset-defaults",
            rust_i18n::t!("settings.maintenance.updates_reset.reset_defaults_btn").into_owned(),
        )
        .tone(SemanticTone::Danger)
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .on_activate(move |window, cx| {
            let _ = reset_view.update(cx, |this, cx| {
                this.request_reset_default_settings(window, cx);
            });
        });

        let mut card = SectionCard::new()
            .title(rust_i18n::t!("settings.maintenance.updates_reset.title").into_owned())
            .header_trailing(version_badge)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.0))
                    .child(check_btn)
                    .child(reset_btn),
            );

        if let Some(result) = self.update_check_result.as_ref() {
            if result.has_update {
                let release_url = result.release_url.clone();
                let open_commands = self.commands.clone();
                let open_release_btn = Button::filled(
                    "settings-open-release-page",
                    rust_i18n::t!("settings.maintenance.updates_reset.open_release_btn")
                        .into_owned(),
                )
                .leading_icon(symbol_icon(Symbol::OPEN_IN_NEW))
                .on_activate(move |_, _| {
                    if let Err(err) = open_path_or_url_in_os(&release_url) {
                        open_commands.notify_error(err.to_string());
                    }
                });

                card = card
                    .child(
                        Banner::new(
                            "settings-update-available-banner",
                            rust_i18n::t!(
                                "settings.maintenance.updates_reset.update_available_desc",
                                current = result.current_version.as_str()
                            )
                            .into_owned(),
                        )
                        .title(
                            rust_i18n::t!(
                                "settings.maintenance.updates_reset.update_available_title",
                                latest = result.latest_version.as_str()
                            )
                            .into_owned(),
                        )
                        .icon(symbol_icon(Symbol::PUBLIC)),
                    )
                    .child(open_release_btn);
            } else {
                card = card.child(
                    Banner::new(
                        "settings-up-to-date-banner",
                        rust_i18n::t!(
                            "settings.maintenance.updates_reset.up_to_date_desc",
                            version = result.current_version.as_str()
                        )
                        .into_owned(),
                    )
                    .title(
                        rust_i18n::t!("settings.maintenance.updates_reset.up_to_date_title")
                            .into_owned(),
                    )
                    .icon(symbol_icon(Symbol::CHECK)),
                );
            }
        }

        card
    }
}
