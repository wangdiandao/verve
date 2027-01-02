//! Data & Maintenance settings category: scoped form state, compact trigger cards for
//! Local Backup (`LocalBackupSheet`) and WebDAV Cloud Sync (`WebDavConfigSheet` + `WebDavHistorySheet`),
//! automatic log retention & directories, sanitized diagnostics, and inline update status & reset.

mod about;
mod backups;
mod diagnostics;
mod local_backup;
mod webdav;
mod webdav_sheet;

pub use local_backup::LocalBackupSheet;
pub use webdav_sheet::WebDavConfigSheet;

use super::SettingsView;
use super::edits::{on_number_change, on_text_change};
use super::validators::{WebDavTestState, sync_number_input, sync_single_input};
use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Styled,
    Subscription, Window, div, px,
};
use gpui_material::{NumberInputState, TextFieldState};
use verve_core::{Revision, SettingsSlice, UpdateCheckResult};

#[derive(Debug, Default)]
struct MaintenanceDirty {
    webdav_url: bool,
    webdav_username: bool,
    webdav_password: bool,
    webdav_remote_dir: bool,
    webdav_passphrase: bool,
    webdav_interval_mins: bool,
}

impl MaintenanceDirty {
    const fn any_webdav(&self) -> bool {
        self.webdav_url
            || self.webdav_username
            || self.webdav_password
            || self.webdav_remote_dir
            || self.webdav_passphrase
            || self.webdav_interval_mins
    }
}

struct MaintenanceInputs {
    local_backup_passphrase: Entity<TextFieldState>,
    local_backup_path: Entity<TextFieldState>,
    webdav_url: Entity<TextFieldState>,
    webdav_username: Entity<TextFieldState>,
    webdav_password: Entity<TextFieldState>,
    webdav_remote_dir: Entity<TextFieldState>,
    webdav_passphrase: Entity<TextFieldState>,
    webdav_interval_mins: Entity<NumberInputState>,
    _subs: Vec<Subscription>,
}

/// Scoped form state for the Data & Maintenance settings category.
#[derive(Default)]
pub(super) struct MaintenanceSectionState {
    inputs: Option<MaintenanceInputs>,
    dirty: MaintenanceDirty,
    local_backup_passphrase_error: Option<String>,
    local_backup_path_error: Option<String>,
    local_backup_busy: bool,
    safety_snapshot_restoring: bool,
    webdav_url_error: Option<String>,
    webdav_interval_error: Option<String>,
    webdav_saving: bool,
    webdav_testing: bool,
    webdav_backing_up: bool,
    webdav_test_state: WebDavTestState,
    diagnostics_exporting: bool,
    checking_updates: bool,
    update_check_result: Option<UpdateCheckResult>,
    synced_revision: Revision,
    synced_locale: String,
}

impl MaintenanceSectionState {
    pub(super) const fn draft_status(&self) -> super::edits::DraftStatus {
        super::edits::DraftStatus {
            dirty: self.dirty.any_webdav(),
            saving: self.webdav_saving,
        }
    }

    pub(super) fn clear_dirty(&mut self) {
        self.dirty = MaintenanceDirty::default();
    }

    fn ensure_inputs(
        &mut self,
        settings: &SettingsSlice,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> &MaintenanceInputs {
        let webdav = &settings.local.webdav;
        let current_locale = rust_i18n::locale().to_string();
        let interval_val = webdav.auto_sync_interval_mins.unwrap_or(0);
        let interval_str = interval_val.to_string();

        if self.inputs.is_none() {
            let local_backup_passphrase = cx.new(|cx| {
                TextFieldState::new(window, cx).masked(true).placeholder(
                    rust_i18n::t!("settings.maintenance.local_backup.passphrase_placeholder")
                        .into_owned(),
                )
            });
            let local_backup_path = cx.new(|cx| {
                TextFieldState::new(window, cx).placeholder(
                    rust_i18n::t!("settings.maintenance.local_backup.path_placeholder")
                        .into_owned(),
                )
            });
            let webdav_url = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(webdav.url.clone())
                    .placeholder(
                        rust_i18n::t!("settings.maintenance.webdav.url_placeholder").into_owned(),
                    )
            });
            let webdav_username = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(webdav.username.clone())
                    .placeholder(
                        rust_i18n::t!("settings.maintenance.webdav.username_placeholder")
                            .into_owned(),
                    )
            });
            let webdav_password = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .masked(true)
                    .default_value(webdav.password.clone())
                    .placeholder(
                        rust_i18n::t!("settings.maintenance.webdav.password_placeholder")
                            .into_owned(),
                    )
            });
            let webdav_remote_dir = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(webdav.remote_dir.clone())
                    .placeholder(
                        rust_i18n::t!("settings.maintenance.webdav.remote_dir_placeholder")
                            .into_owned(),
                    )
            });
            let webdav_passphrase = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .masked(true)
                    .default_value(webdav.backup_passphrase.clone())
                    .placeholder(
                        rust_i18n::t!("settings.maintenance.webdav.passphrase_placeholder")
                            .into_owned(),
                    )
            });
            let webdav_interval_mins = cx.new(|cx| {
                NumberInputState::new(window, cx)
                    .bounds(0.0, 10080.0)
                    .step(5.0)
                    .precision(0)
                    .default_value(f64::from(interval_val), window, cx)
            });

            let subs = vec![
                on_text_change(cx, &local_backup_passphrase, |this| {
                    this.maintenance.local_backup_passphrase_error = None;
                }),
                on_text_change(cx, &local_backup_path, |this| {
                    this.maintenance.local_backup_path_error = None;
                }),
                on_text_change(cx, &webdav_url, |this| {
                    this.maintenance.dirty.webdav_url = true;
                    this.maintenance.webdav_url_error = None;
                    this.maintenance.webdav_test_state = WebDavTestState::Idle;
                }),
                on_text_change(cx, &webdav_username, |this| {
                    this.maintenance.dirty.webdav_username = true;
                }),
                on_text_change(cx, &webdav_password, |this| {
                    this.maintenance.dirty.webdav_password = true;
                }),
                on_text_change(cx, &webdav_remote_dir, |this| {
                    this.maintenance.dirty.webdav_remote_dir = true;
                }),
                on_text_change(cx, &webdav_passphrase, |this| {
                    this.maintenance.dirty.webdav_passphrase = true;
                }),
                on_number_change(cx, &webdav_interval_mins, |this| {
                    this.maintenance.dirty.webdav_interval_mins = true;
                    this.maintenance.webdav_interval_error = None;
                }),
            ];

            self.synced_revision = settings.revision;
            self.synced_locale = current_locale;
            return self.inputs.insert(MaintenanceInputs {
                local_backup_passphrase,
                local_backup_path,
                webdav_url,
                webdav_username,
                webdav_password,
                webdav_remote_dir,
                webdav_passphrase,
                webdav_interval_mins,
                _subs: subs,
            });
        }

        let inputs = self.inputs.as_ref().unwrap();
        if settings.revision != self.synced_revision {
            sync_single_input(
                &inputs.webdav_url,
                self.dirty.webdav_url,
                &webdav.url,
                window,
                cx,
            );
            sync_single_input(
                &inputs.webdav_username,
                self.dirty.webdav_username,
                &webdav.username,
                window,
                cx,
            );
            sync_single_input(
                &inputs.webdav_password,
                self.dirty.webdav_password,
                &webdav.password,
                window,
                cx,
            );
            sync_single_input(
                &inputs.webdav_remote_dir,
                self.dirty.webdav_remote_dir,
                &webdav.remote_dir,
                window,
                cx,
            );
            sync_single_input(
                &inputs.webdav_passphrase,
                self.dirty.webdav_passphrase,
                &webdav.backup_passphrase,
                window,
                cx,
            );
            sync_number_input(
                &inputs.webdav_interval_mins,
                self.dirty.webdav_interval_mins,
                &interval_str,
                window,
                cx,
            );
            self.synced_revision = settings.revision;
        }
        if current_locale != self.synced_locale {
            inputs.local_backup_passphrase.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.maintenance.local_backup.passphrase_placeholder")
                        .into_owned(),
                    window,
                    cx,
                );
            });
            inputs.local_backup_path.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.maintenance.local_backup.path_placeholder")
                        .into_owned(),
                    window,
                    cx,
                );
            });
            inputs.webdav_url.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.maintenance.webdav.url_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.webdav_username.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.maintenance.webdav.username_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.webdav_password.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.maintenance.webdav.password_placeholder").into_owned(),
                    window,
                    cx,
                );
            });
            inputs.webdav_remote_dir.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.maintenance.webdav.remote_dir_placeholder")
                        .into_owned(),
                    window,
                    cx,
                );
            });
            inputs.webdav_passphrase.update(cx, |state, cx| {
                state.set_placeholder(
                    rust_i18n::t!("settings.maintenance.webdav.passphrase_placeholder")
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
    pub(super) fn render_maintenance_category(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let settings = self.store.read(cx).settings().clone();
        let _ = self.maintenance.ensure_inputs(&settings, window, cx);

        div()
            .id("settings-category-maintenance")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(24.0))
            .child(self.render_backup_and_migration_section(&settings, cx))
            .child(self.render_logs_and_diagnostics_section(&settings, cx))
            .child(self.render_about_section(&settings, cx))
    }
}
