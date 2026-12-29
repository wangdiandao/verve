//! Data & Maintenance settings category: scoped form state, compact trigger cards for
//! Local Backup (`LocalBackupSheet`) and WebDAV Cloud Sync (`WebDavConfigSheet` + `WebDavHistorySheet`),
//! automatic log retention & directories, sanitized diagnostics, and inline update status & reset.

mod schedule;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, PathPromptOptions,
    Render, SharedString, Styled, Subscription, Window, div, px,
};
use gpui_material::theme::ColorRole;
use gpui_material::{
    Button, ChoiceOption, ControlSize, ListSection, NumberInputEvent, NumberInputState,
    SemanticTone, Text, TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{DEFAULT_WEBDAV_REMOTE_DIR, WebDavConfig};
use verve_core::{
    DEFAULT_GITHUB_REPO_URL, Revision, SettingsSlice, UpdateCheckResult, UpdateStage,
    WebDavSyncOutcome, WebDavSyncStatus,
};
use verve_ui_kit::{
    SegmentedGroup, SegmentedRow, SheetBody, SheetFooter, SoftBurstEmblem, TonalPill,
    TonalPillTone, VerveLogoMark, format_bytes, format_unix_datetime, theme_tokens,
};

use super::diagnostics_sheet::DiagnosticPreviewSheet;
use super::safety_snapshots_sheet::LocalSafetySnapshotsSheet;
use super::validators::{
    AppDirKind, WebDavTestState, open_path_or_url_in_os, parse_optional_interval_mins,
    reset_number_input, reset_single_input, sync_number_input, sync_single_input,
    validate_http_url,
};
use super::webdav_sheet::WebDavHistorySheet;
use super::{
    SettingsView, editorial_list_section, editorial_number_input, editorial_secure_field,
    editorial_text_field, setting_action_item, setting_choice_tile, setting_content_item,
    setting_switch_tile, tonal_banner, validation_error_pill,
};
use crate::shell::nav::{github_icon, symbol_icon};
use crate::shell::{ConfirmDialogSpec, SideSheetSpec, open_update_dialog};

const LOG_RETENTION_PRESETS: [u32; 5] = [0, 3, 7, 14, 30];

#[derive(Debug, Default)]
pub(super) struct MaintenanceDirty {
    pub(super) webdav_url: bool,
    pub(super) webdav_username: bool,
    pub(super) webdav_password: bool,
    pub(super) webdav_remote_dir: bool,
    pub(super) webdav_passphrase: bool,
    pub(super) webdav_interval_mins: bool,
}

impl MaintenanceDirty {
    pub(super) const fn any_webdav(&self) -> bool {
        self.webdav_url
            || self.webdav_username
            || self.webdav_password
            || self.webdav_remote_dir
            || self.webdav_passphrase
            || self.webdav_interval_mins
    }
}

fn format_webdav_sync_pill_parts(
    backing_up: bool,
    status: Option<&WebDavSyncStatus>,
) -> Option<(String, TonalPillTone, bool)> {
    if backing_up {
        return Some((
            rust_i18n::t!("settings.maintenance.webdav.sync_status_syncing").into_owned(),
            TonalPillTone::Secondary,
            true,
        ));
    }
    let status = status?;
    match status.outcome {
        WebDavSyncOutcome::Uploaded => Some((
            rust_i18n::t!(
                "settings.maintenance.webdav.sync_status_uploaded",
                time = format_unix_datetime(status.at_unix_secs)
            )
            .into_owned(),
            TonalPillTone::Success,
            true,
        )),
        WebDavSyncOutcome::SkippedUnchanged => Some((
            rust_i18n::t!(
                "settings.maintenance.webdav.sync_status_unchanged",
                time = format_unix_datetime(status.at_unix_secs)
            )
            .into_owned(),
            TonalPillTone::Neutral,
            true,
        )),
        WebDavSyncOutcome::Failed => {
            let label = if status.consecutive_failures > 0 {
                rust_i18n::t!(
                    "settings.maintenance.webdav.sync_status_retrying",
                    count = status.consecutive_failures
                )
                .into_owned()
            } else {
                rust_i18n::t!("settings.maintenance.webdav.sync_status_failed").into_owned()
            };
            Some((label, TonalPillTone::Error, true))
        }
    }
}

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

fn format_webdav_pill_url(raw_url: &str) -> String {
    let redacted = verve_ui_kit::redact_url(raw_url);
    let mut chars = redacted.chars();
    let prefix: String = chars.by_ref().take(30).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        redacted
    }
}

pub(super) struct MaintenanceInputs {
    pub(super) local_backup_passphrase: Entity<TextFieldState>,
    pub(super) local_backup_path: Entity<TextFieldState>,
    pub(super) webdav_url: Entity<TextFieldState>,
    pub(super) webdav_username: Entity<TextFieldState>,
    pub(super) webdav_password: Entity<TextFieldState>,
    pub(super) webdav_remote_dir: Entity<TextFieldState>,
    pub(super) webdav_passphrase: Entity<TextFieldState>,
    pub(super) webdav_interval_mins: Entity<NumberInputState>,
    _subs: Vec<Subscription>,
}

/// Scoped form state for the Data & Maintenance settings category.
#[derive(Default)]
pub(super) struct MaintenanceSectionState {
    inputs: Option<MaintenanceInputs>,
    pub(super) dirty: MaintenanceDirty,
    pub(super) local_backup_passphrase_error: Option<String>,
    pub(super) local_backup_path_error: Option<String>,
    pub(super) local_backup_busy: bool,
    pub(super) safety_snapshot_restoring: bool,
    pub(super) webdav_url_error: Option<String>,
    pub(super) webdav_interval_error: Option<String>,
    pub(super) webdav_saving: bool,
    pub(super) webdav_testing: bool,
    pub(super) webdav_backing_up: bool,
    pub(super) webdav_test_state: WebDavTestState,
    pub(super) diagnostics_exporting: bool,
    pub(super) checking_updates: bool,
    pub(super) update_check_result: Option<UpdateCheckResult>,
    synced_revision: Revision,
    synced_locale: String,
}

impl MaintenanceSectionState {
    pub(super) fn clear_dirty(&mut self) {
        self.dirty = MaintenanceDirty::default();
    }

    pub(super) fn ensure_inputs(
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
                cx.subscribe(
                    &local_backup_passphrase,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.maintenance.local_backup_passphrase_error = None;
                            cx.notify();
                        }
                    },
                ),
                cx.subscribe(&local_backup_path, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.maintenance.local_backup_path_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(&webdav_url, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.maintenance.dirty.webdav_url = true;
                        this.maintenance.webdav_url_error = None;
                        this.maintenance.webdav_test_state = WebDavTestState::Idle;
                        cx.notify();
                    }
                }),
                cx.subscribe(&webdav_username, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.maintenance.dirty.webdav_username = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&webdav_password, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.maintenance.dirty.webdav_password = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&webdav_remote_dir, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.maintenance.dirty.webdav_remote_dir = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&webdav_passphrase, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.maintenance.dirty.webdav_passphrase = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &webdav_interval_mins,
                    |this, _, ev: &NumberInputEvent, cx| {
                        if matches!(ev, NumberInputEvent::Change(_)) {
                            this.maintenance.dirty.webdav_interval_mins = true;
                            this.maintenance.webdav_interval_error = None;
                            cx.notify();
                        }
                    },
                ),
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

/// Scoped `440px` side sheet for local encrypted backup export and restore.
pub struct LocalBackupSheet {
    schedule: Option<Entity<schedule::Panel>>,
    settings_view: Entity<SettingsView>,
    _sub: Subscription,
}

impl LocalBackupSheet {
    fn switch(&mut self, automatic: bool, window: &mut Window, cx: &mut Context<Self>) {
        if automatic && self.schedule.is_none() {
            let parent = cx.weak_entity();
            let commands = self.settings_view.read(cx).commands.clone();
            self.schedule = Some(cx.new(|cx| schedule::Panel::new(parent, commands, window, cx)));
        } else if !automatic {
            self.schedule = None;
        }
        cx.notify();
    }
    pub(super) fn new(settings_view: Entity<SettingsView>, cx: &mut Context<Self>) -> Self {
        let sub = cx.observe(&settings_view, |_, _, cx| cx.notify());
        Self {
            schedule: None,
            settings_view,
            _sub: sub,
        }
    }
}

impl Render for LocalBackupSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let mut tabs = div().flex().gap(px(6.)).px(px(20.));
        for (id, label, automatic) in [
            (
                "backup-files",
                rust_i18n::t!("settings.maintenance.schedule.files"),
                false,
            ),
            (
                "backup-schedule",
                rust_i18n::t!("settings.maintenance.schedule.schedule"),
                true,
            ),
        ] {
            let weak = cx.weak_entity();
            let selected = self.schedule.is_some() == automatic;
            tabs = tabs.child(
                Button::new(id, label.into_owned())
                    .size(ControlSize::Small)
                    .variant(if selected {
                        gpui_material::ButtonVariant::Filled
                    } else {
                        gpui_material::ButtonVariant::FilledTonal
                    })
                    .on_activate(move |window, cx| {
                        let _ = weak.update(cx, |this, cx| this.switch(automatic, window, cx));
                    }),
            );
        }
        let root = div()
            .id("settings-local-backup-sheet")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(tabs);
        if let Some(panel) = &self.schedule {
            return root.child(panel.clone());
        }
        let (pass_ent, path_ent, pass_err, path_err, busy, undo_snap, undo_busy) =
            self.settings_view.update(cx, |v, cx| {
                let settings = v.store.read(cx).settings().clone();
                let runtime = v.store.read(cx).runtime().clone();
                let inputs = v.maintenance.ensure_inputs(&settings, window, cx);
                (
                    inputs.local_backup_passphrase.clone(),
                    inputs.local_backup_path.clone(),
                    v.maintenance.local_backup_passphrase_error.clone(),
                    v.maintenance.local_backup_path_error.clone(),
                    v.maintenance.local_backup_busy,
                    runtime.latest_undo_restore_snapshot.clone(),
                    v.maintenance.safety_snapshot_restoring,
                )
            });

        let pass_field = editorial_secure_field(
            "settings-local-backup-passphrase",
            rust_i18n::t!("settings.maintenance.local_backup.passphrase_label").into_owned(),
            &pass_ent,
            &tokens,
        )
        .invalid(pass_err.is_some());

        let path_field = editorial_text_field(
            "settings-local-backup-path",
            rust_i18n::t!("settings.maintenance.local_backup.path_label").into_owned(),
            &path_ent,
            &tokens,
        )
        .invalid(path_err.is_some());

        let browse_view = self.settings_view.clone();
        let browse_btn = Button::tonal(
            "settings-local-backup-browse",
            rust_i18n::t!("settings.maintenance.local_backup.browse_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::FOLDER_OPEN))
        .on_activate(move |window, cx| {
            browse_view.update(cx, |this, cx| {
                this.browse_local_backup_file(window, cx);
            });
        });

        let destination = path_ent.read(cx).value();
        let managed = std::path::Path::new(destination.trim())
            .parent()
            .is_some_and(|dir| dir.ends_with("backups/automatic"));
        let export_view = self.settings_view.clone();
        let export_btn = Button::filled(
            "settings-local-backup-export",
            rust_i18n::t!("settings.maintenance.local_backup.export_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::DOWNLOAD))
        .disabled(managed)
        .loading(busy)
        .on_activate(move |window, cx| {
            export_view.update(cx, |this, cx| {
                this.export_local_backup(window, cx);
            });
        });

        let restore_view = self.settings_view.clone();
        let restore_btn = Button::tonal(
            "settings-local-backup-restore",
            rust_i18n::t!("settings.maintenance.local_backup.restore_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::UPLOAD_FILE))
        .disabled(busy)
        .on_activate(move |window, cx| {
            restore_view.update(cx, |this, cx| {
                this.request_restore_local_backup(window, cx);
            });
        });

        let mut pass_row = SegmentedRow::new().child(pass_field);
        if let Some(err) = pass_err {
            pass_row = pass_row.child(div().pt(px(8.0)).child(validation_error_pill(err)));
        }

        let mut path_row = SegmentedRow::new().child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(div().flex_1().min_w_0().child(path_field))
                .child(browse_btn),
        );
        if let Some(err) = path_err {
            path_row = path_row.child(div().pt(px(8.0)).child(validation_error_pill(err)));
        }

        let form_group = SegmentedGroup::new().row(pass_row).row(path_row);

        let mut body = SheetBody::new();
        if let Some(snap) = undo_snap {
            let undo_view = self.settings_view.clone();
            let snap_id = snap.id.clone();
            let undo_btn = Button::tonal(
                "settings-local-backup-undo-restore",
                rust_i18n::t!("settings.maintenance.safety_snapshots.undo_btn").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::UNDO))
            .loading(undo_busy)
            .on_activate(move |window, cx| {
                undo_view.update(cx, |this, cx| {
                    this.execute_undo_last_restore(snap_id.clone(), window, cx);
                });
            });
            let time_str = format_unix_datetime(snap.created_at_unix_secs as i64);
            body = body.child(
                tonal_banner(
                    "settings-local-backup-undo-banner",
                    rust_i18n::t!(
                        "settings.maintenance.safety_snapshots.undo_ready_banner",
                        time = time_str.as_str()
                    )
                    .into_owned(),
                    SemanticTone::Info,
                )
                .icon(symbol_icon(Symbol::HISTORY))
                .actions_content(undo_btn),
            );
        }
        body = body.child(form_group);

        root.child(body)
            .child(SheetFooter::new().child(restore_btn).child(export_btn))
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

impl SettingsView {
    /// Returns the latest update check result, if [`Self::check_for_updates`] has completed.
    pub fn update_check_result(&self) -> Option<&UpdateCheckResult> {
        self.maintenance.update_check_result.as_ref()
    }

    /// Returns the most recent WebDAV test status.
    pub fn webdav_test_state(&self) -> &WebDavTestState {
        &self.maintenance.webdav_test_state
    }

    /// Opens the scoped `440px` [`LocalBackupSheet`] drawer.
    pub fn open_local_backup_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity();
        let sheet = cx.new(|cx| LocalBackupSheet::new(view, cx));
        let spec = SideSheetSpec::new(
            rust_i18n::t!("settings.maintenance.local_backup.title").into_owned(),
            sheet.into(),
        )
        .width(px(440.0));
        self.shell.open_sheet(spec, window, cx);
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

    /// Updates the local backup passphrase & path drafts programmatically (used by tests).
    pub fn set_local_backup_drafts(
        &mut self,
        passphrase: impl Into<SharedString>,
        path: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let (pass_e, path_e) = {
            let inputs = self.maintenance.ensure_inputs(&settings, window, cx);
            (
                inputs.local_backup_passphrase.clone(),
                inputs.local_backup_path.clone(),
            )
        };
        let passphrase = passphrase.into();
        let path = path.into();
        pass_e.update(cx, |state, cx| state.set_value(passphrase, window, cx));
        path_e.update(cx, |state, cx| state.set_value(path, window, cx));
        self.maintenance.local_backup_passphrase_error = None;
        self.maintenance.local_backup_path_error = None;
        cx.notify();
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

    /// Opens an OS file picker to select an existing `.verve-backup` archive path.
    pub fn browse_local_backup_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let Ok(Ok(Some(paths))) = receiver.await else {
                    return;
                };
                if let Some(path) = paths.into_iter().next() {
                    let path_str = path.to_string_lossy().into_owned();
                    let _ = cx.update(|window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            let settings = this.store.read(cx).settings().clone();
                            let path_e = this
                                .maintenance
                                .ensure_inputs(&settings, window, cx)
                                .local_backup_path
                                .clone();
                            path_e.update(cx, |state, cx| {
                                state.set_value(path_str, window, cx);
                            });
                            this.maintenance.local_backup_path_error = None;
                            cx.notify();
                        });
                    });
                }
            })
            .detach();
    }

    /// Validates passphrase & path (defaulting to `<backups_dir>/verve-backup.verve-backup`
    /// if path is blank) and exports an encrypted local backup archive.
    pub fn export_local_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.maintenance.local_backup_busy {
            return false;
        }
        let settings = self.store.read(cx).settings().clone();
        let (pass_e, path_e) = {
            let inputs = self.maintenance.ensure_inputs(&settings, window, cx);
            (
                inputs.local_backup_passphrase.clone(),
                inputs.local_backup_path.clone(),
            )
        };

        let passphrase = pass_e.read(cx).value().to_string();
        if passphrase.is_empty() {
            self.maintenance.local_backup_passphrase_error = Some(
                rust_i18n::t!("settings.maintenance.local_backup.passphrase_required").into_owned(),
            );
            cx.notify();
            return false;
        }

        let explicit_path = path_e.read(cx).value().trim().to_owned();
        self.maintenance.local_backup_passphrase_error = None;
        self.maintenance.local_backup_path_error = None;
        self.maintenance.local_backup_busy = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let target_path = if !explicit_path.is_empty() {
                    PathBuf::from(explicit_path)
                } else {
                    match commands.request_get_app_directories().await {
                        Ok(dirs) => {
                            let ts = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0);
                            dirs.backups_dir
                                .join(format!("verve-backup-{ts}.verve-backup"))
                        }
                        Err(err) => {
                            let _ = cx.update(|_, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.maintenance.local_backup_busy = false;
                                    this.commands.notify_core_error(&err);
                                    cx.notify();
                                });
                            });
                            return;
                        }
                    }
                };

                let res = commands
                    .request_export_local_backup(target_path.clone(), passphrase)
                    .await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.maintenance.local_backup_busy = false;
                        match res {
                            Ok(meta) => {
                                if let Some(inputs) = this.maintenance.inputs.as_ref() {
                                    let saved_path = target_path.to_string_lossy().into_owned();
                                    inputs.local_backup_path.update(cx, |state, cx| {
                                        state.set_value(saved_path, window, cx);
                                    });
                                }
                                let size = format_bytes(meta.size_bytes);
                                this.commands.notify_info(
                                    rust_i18n::t!(
                                        "settings.maintenance.local_backup.exported_toast",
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

    /// Validates passphrase & path and opens a destructive confirmation dialog before restoring.
    pub fn request_restore_local_backup(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let settings = self.store.read(cx).settings().clone();
        let (pass_e, path_e) = {
            let inputs = self.maintenance.ensure_inputs(&settings, window, cx);
            (
                inputs.local_backup_passphrase.clone(),
                inputs.local_backup_path.clone(),
            )
        };

        let passphrase = pass_e.read(cx).value().to_string();
        if passphrase.is_empty() {
            self.maintenance.local_backup_passphrase_error = Some(
                rust_i18n::t!("settings.maintenance.local_backup.passphrase_required").into_owned(),
            );
            cx.notify();
            return false;
        }

        let path_str = path_e.read(cx).value().trim().to_owned();
        if path_str.is_empty() {
            self.maintenance.local_backup_path_error =
                Some(rust_i18n::t!("settings.maintenance.local_backup.path_required").into_owned());
            cx.notify();
            return false;
        }

        self.maintenance.local_backup_passphrase_error = None;
        self.maintenance.local_backup_path_error = None;
        cx.notify();

        let weak = cx.weak_entity();
        super::restore_review::open(
            &self.shell,
            self.commands.clone(),
            verve_core::RestoreSource::Local(PathBuf::from(path_str)),
            Some(passphrase),
            move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.sync_appearance_from_store(window, cx);
                    this.commands.notify_info(
                        rust_i18n::t!("settings.maintenance.local_backup.restored_toast")
                            .into_owned(),
                    );
                    cx.notify();
                });
            },
            window,
            cx,
        );
        true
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

    /// Opens the scoped 480px [`LocalSafetySnapshotsSheet`] side sheet listing automatic
    /// `pre-restore-*` and `import-*` safety snapshots.
    pub fn open_safety_snapshots_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands.clone();
        let shell = self.shell.clone();
        let sheet = cx.new(|cx| LocalSafetySnapshotsSheet::new(commands, shell, window, cx));
        let spec = SideSheetSpec::new(
            rust_i18n::t!("settings.maintenance.safety_snapshots.sheet_title").into_owned(),
            sheet.into(),
        )
        .width(px(480.0));
        self.shell.open_sheet(spec, window, cx);
    }

    /// Executes one-click Undo Restore for the latest `pre-restore-*` local safety snapshot.
    pub fn execute_undo_last_restore(
        &mut self,
        snapshot_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.maintenance.safety_snapshot_restoring {
            return;
        }
        self.maintenance.safety_snapshot_restoring = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_restore_local_safety_snapshot(snapshot_id)
                    .await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.maintenance.safety_snapshot_restoring = false;
                        match res {
                            Ok(()) => {
                                this.sync_appearance_from_store(window, cx);
                                this.commands.notify_info(
                                    rust_i18n::t!(
                                        "settings.maintenance.safety_snapshots.undo_done_toast"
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
    }

    /// Persists automatic log retention days and runs immediate expired log cleanup.
    pub fn apply_log_retention_days(
        &mut self,
        days: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let commands = self.commands.clone();
        window
            .spawn(cx, async move |_| {
                match commands.request_set_log_retention_days(days).await {
                    Ok(deleted) if deleted > 0 => {
                        commands.notify_info(
                            rust_i18n::t!(
                                "settings.maintenance.logs_dirs.cleanup_done_toast",
                                count = deleted
                            )
                            .into_owned(),
                        );
                    }
                    Ok(_) => {
                        commands.notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
                    }
                    Err(err) => {
                        commands.notify_core_error(&err);
                    }
                }
            })
            .detach();
    }

    /// Immediately cleans up expired log files and displays a summary toast.
    pub fn cleanup_logs_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands.clone();
        window
            .spawn(cx, async move |_| {
                match commands.request_cleanup_logs_now().await {
                    Ok(deleted) => {
                        commands.notify_info(
                            rust_i18n::t!(
                                "settings.maintenance.logs_dirs.cleanup_done_toast",
                                count = deleted
                            )
                            .into_owned(),
                        );
                    }
                    Err(err) => {
                        commands.notify_core_error(&err);
                    }
                }
            })
            .detach();
    }

    /// Resolves and opens one of Verve's managed application directories in the host OS file manager.
    pub fn open_app_directory(
        &self,
        kind: AppDirKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let commands = self.commands.clone();
        window
            .spawn(cx, async move |_| {
                match commands.request_get_app_directories().await {
                    Ok(dirs) => {
                        let target = match kind {
                            AppDirKind::Data => dirs.data_dir,
                            AppDirKind::Logs => dirs.logs_dir,
                            AppDirKind::Runtime => dirs.runtime_dir,
                        };
                        if let Err(err) = open_path_or_url_in_os(&target.to_string_lossy()) {
                            commands.notify_error(
                                rust_i18n::t!(
                                    "settings.maintenance.logs_dirs.open_dir_error",
                                    error = err.to_string()
                                )
                                .into_owned(),
                            );
                        }
                    }
                    Err(err) => {
                        commands.notify_core_error(&err);
                    }
                }
            })
            .detach();
    }

    /// Opens a cancellable system route check in the settings sheet host.
    pub fn open_network_check_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands.clone();
        let sheet = cx.new(|cx| super::network_check::NetworkCheck::new(commands, window, cx));
        let title = rust_i18n::t!("settings.maintenance.network_check.sheet").into_owned();
        self.shell.open_sheet(
            SideSheetSpec::new(title, sheet.into()).width(px(560.0)),
            window,
            cx,
        );
    }

    /// Opens the scoped `640px` [`DiagnosticPreviewSheet`] in the shell's right-hand side sheet host.
    pub fn open_diagnostic_preview_sheet(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<DiagnosticPreviewSheet> {
        let title = rust_i18n::t!("settings.maintenance.diagnostics.preview_title").into_owned();
        let commands = self.commands.clone();
        let sheet = cx.new(|cx| DiagnosticPreviewSheet::new(commands, window, cx));
        self.shell.open_sheet(
            SideSheetSpec::new(title, sheet.clone().into()).width(px(640.0)),
            window,
            cx,
        );
        sheet
    }

    /// Exports a sanitized `.zip` diagnostic bundle to the managed app data directory.
    pub fn export_diagnostic_bundle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.maintenance.diagnostics_exporting {
            return;
        }
        self.maintenance.diagnostics_exporting = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = async {
                    let dirs = commands.request_get_app_directories().await?;
                    let ts = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    let dest = dirs.data_dir.join(format!("verve-diagnostics-{ts}.zip"));
                    commands.export_diagnostic_bundle(dest.clone()).await?;
                    Ok::<PathBuf, verve_core::CoreError>(dest)
                }
                .await;

                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.maintenance.diagnostics_exporting = false;
                        cx.notify();
                    });
                    match res {
                        Ok(dest) => {
                            let path_display = dest.display().to_string();
                            commands.notify_info(
                                rust_i18n::t!(
                                    "settings.maintenance.diagnostics.export_success_toast",
                                    path = path_display.as_str()
                                )
                                .into_owned(),
                            );
                        }
                        Err(err) => commands.notify_core_error(&err),
                    }
                });
            })
            .detach();
    }

    /// Exports a sanitized `.zip` diagnostic bundle to an explicit destination file path.
    pub fn export_diagnostic_bundle_to(
        &mut self,
        dest_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.maintenance.diagnostics_exporting {
            return;
        }
        self.maintenance.diagnostics_exporting = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.export_diagnostic_bundle(dest_path.clone()).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.maintenance.diagnostics_exporting = false;
                        cx.notify();
                    });
                    match res {
                        Ok(()) => {
                            let path_display = dest_path.display().to_string();
                            commands.notify_info(
                                rust_i18n::t!(
                                    "settings.maintenance.diagnostics.export_success_toast",
                                    path = path_display.as_str()
                                )
                                .into_owned(),
                            );
                        }
                        Err(err) => commands.notify_core_error(&err),
                    }
                });
            })
            .detach();
    }

    /// Queries upstream GitHub Releases for a newer version of Verve and opens the CHANGELOG
    /// Update Dialog immediately when a newer release is available.
    pub fn check_for_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.maintenance.checking_updates {
            return;
        }
        self.maintenance.checking_updates = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_check_for_updates().await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.maintenance.checking_updates = false;
                        match res {
                            Ok(result) => {
                                let has_update = result.has_update;
                                let current_version = result.current_version.clone();
                                this.maintenance.update_check_result = Some(result);
                                if has_update {
                                    this.open_update_changelog_dialog(window, cx);
                                } else {
                                    this.commands.notify_info(
                                        rust_i18n::t!(
                                            "settings.maintenance.about.up_to_date_toast",
                                            version = current_version.as_str()
                                        )
                                        .into_owned(),
                                    );
                                }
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

    /// Opens the centered Update Dialog showing CHANGELOG and download/install controls.
    pub fn open_update_changelog_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = open_update_dialog(
            self.store.clone(),
            self.commands.clone(),
            self.shell.clone(),
            window,
            cx,
        );
    }

    /// Toggles automatic startup update checks (`local.auto_check_updates`).
    pub fn toggle_auto_check_updates(&self, enabled: bool) {
        self.commands.set_auto_check_updates(enabled);
    }

    /// Opens the destructive confirmation dialog before resetting settings to safe defaults.
    pub fn request_reset_default_settings(&self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!("settings.maintenance.updates_reset.reset_confirm_title").into_owned(),
            rust_i18n::t!("settings.maintenance.updates_reset.reset_confirm_desc").into_owned(),
            rust_i18n::t!("settings.maintenance.updates_reset.reset_confirm_btn").into_owned(),
            move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.execute_reset_default_settings(window, cx);
                });
            },
        )
        .destructive(true);
        self.shell.open_confirm(spec, window, cx);
    }

    fn execute_reset_default_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_reset_default_settings(true).await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| match res {
                        Ok(()) => {
                            this.clear_all_dirty();
                            this.sync_appearance_from_store(window, cx);
                            this.commands.notify_info(
                                rust_i18n::t!(
                                    "settings.maintenance.updates_reset.reset_done_toast"
                                )
                                .into_owned(),
                            );
                            cx.notify();
                        }
                        Err(err) => {
                            this.commands.notify_core_error(&err);
                        }
                    });
                });
            })
            .detach();
    }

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

    /// Unified segmented containment stack for Local Encrypted Backup, WebDAV Cloud Sync, and
    /// multi-client migration (full forms open in floating SideSheets).
    fn render_backup_and_migration_section(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let webdav = &settings.local.webdav;

        // 1. Local Encrypted Backup row
        let local_view = cx.weak_entity();
        let open_local_btn = Button::tonal(
            "settings-local-backup-open-sheet",
            rust_i18n::t!("settings.maintenance.local_backup.open_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::DOWNLOAD))
        .on_activate(move |window, cx| {
            let _ = local_view.update(cx, |this, cx| {
                this.open_local_backup_sheet(window, cx);
            });
        });

        let local_row = setting_action_item(
            "settings-local-backup-row",
            rust_i18n::t!("settings.maintenance.local_backup.title").into_owned(),
            None,
            self.target(super::Field::Backup, open_local_btn),
            &tokens,
        );

        // 2. WebDAV Cloud Sync row
        let runtime = self.store.read(cx).runtime().clone();
        let backup_busy = self.maintenance.webdav_backing_up || runtime.webdav_backing_up;
        let webdav_status_pill = match &self.maintenance.webdav_test_state {
            WebDavTestState::Ok => Some(
                TonalPill::new(rust_i18n::t!("settings.maintenance.webdav.status_ok").into_owned())
                    .tone(TonalPillTone::Success)
                    .leading_dot(true)
                    .into_any_element(),
            ),
            WebDavTestState::Failed(_) => Some(
                TonalPill::new(
                    rust_i18n::t!("settings.maintenance.webdav.status_failed").into_owned(),
                )
                .tone(TonalPillTone::Error)
                .leading_dot(true)
                .into_any_element(),
            ),
            WebDavTestState::Idle => {
                if let Some((label, tone, dot)) =
                    format_webdav_sync_pill_parts(backup_busy, runtime.webdav_sync_status.as_ref())
                {
                    Some(
                        div()
                            .id("settings-webdav-sync-status-pill")
                            .child(TonalPill::new(label).tone(tone).leading_dot(dot))
                            .into_any_element(),
                    )
                } else if webdav.enabled {
                    Some(
                        TonalPill::new(
                            rust_i18n::t!("settings.maintenance.webdav.enabled").into_owned(),
                        )
                        .tone(TonalPillTone::Success)
                        .leading_dot(true)
                        .into_any_element(),
                    )
                } else if !webdav.url.trim().is_empty() {
                    Some(
                        div()
                            .max_w(px(220.0))
                            .min_w_0()
                            .overflow_hidden()
                            .child(
                                TonalPill::new(format_webdav_pill_url(&webdav.url))
                                    .tone(TonalPillTone::Neutral),
                            )
                            .into_any_element(),
                    )
                } else {
                    None
                }
            }
        };

        let config_view = cx.weak_entity();
        let config_btn = Button::tonal(
            "settings-webdav-open-config",
            rust_i18n::t!("settings.maintenance.webdav.configure_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::TUNE))
        .on_activate(move |window, cx| {
            let _ = config_view.update(cx, |this, cx| {
                this.open_webdav_config_sheet(window, cx);
            });
        });

        let backup_view = cx.weak_entity();
        let backup_btn = Button::tonal(
            "settings-webdav-backup-now",
            rust_i18n::t!("settings.maintenance.webdav.backup_now_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::UPLOAD_FILE))
        .loading(backup_busy)
        .disabled(webdav.url.trim().is_empty())
        .on_activate(move |window, cx| {
            let _ = backup_view.update(cx, |this, cx| {
                this.backup_webdav_now(window, cx);
            });
        });

        let history_view = cx.weak_entity();
        let history_btn = Button::text(
            "settings-webdav-history",
            rust_i18n::t!("settings.maintenance.webdav.history_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CLOUD_DOWNLOAD))
        .on_activate(move |window, cx| {
            let _ = history_view.update(cx, |this, cx| {
                this.open_webdav_history_sheet(window, cx);
            });
        });

        let webdav_row = setting_action_item(
            "settings-webdav-row",
            rust_i18n::t!("settings.maintenance.webdav.title").into_owned(),
            webdav_status_pill,
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(self.target(super::Field::WebDav, config_btn))
                .child(backup_btn)
                .child(history_btn),
            &tokens,
        );

        // 3. Multi-client migration row
        let import_row = self.render_client_import_item(&tokens, cx);

        // 4. Local safety snapshots & one-click Undo Restore row
        let undo_snapshot = runtime.latest_undo_restore_snapshot.clone();
        let undo_pill = undo_snapshot.as_ref().map(|snap| {
            div()
                .id("settings-undo-restore-pill")
                .child(
                    TonalPill::new(format_unix_datetime(snap.created_at_unix_secs as i64))
                        .tone(TonalPillTone::Secondary)
                        .leading_dot(true),
                )
                .into_any_element()
        });

        let mut safety_actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        if let Some(snap) = undo_snapshot {
            let undo_view = cx.weak_entity();
            let snap_id = snap.id;
            let undo_btn = Button::tonal(
                "settings-undo-restore-btn",
                rust_i18n::t!("settings.maintenance.safety_snapshots.undo_btn").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::UNDO))
            .loading(self.maintenance.safety_snapshot_restoring)
            .on_activate(move |window, cx| {
                let _ = undo_view.update(cx, |this, cx| {
                    this.execute_undo_last_restore(snap_id.clone(), window, cx);
                });
            });
            safety_actions = safety_actions.child(undo_btn);
        }
        let browse_snaps_view = cx.weak_entity();
        let browse_snaps_btn = Button::text(
            "settings-safety-snapshots-open-sheet",
            rust_i18n::t!("settings.maintenance.safety_snapshots.browse_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::HISTORY))
        .on_activate(move |window, cx| {
            let _ = browse_snaps_view.update(cx, |this, cx| {
                this.open_safety_snapshots_sheet(window, cx);
            });
        });
        safety_actions =
            safety_actions.child(self.target(super::Field::SafetySnapshots, browse_snaps_btn));

        let safety_snapshots_row = setting_action_item(
            "settings-safety-snapshots-row",
            rust_i18n::t!("settings.maintenance.safety_snapshots.title").into_owned(),
            undo_pill,
            safety_actions,
            &tokens,
        );

        // 5. Reset default settings row
        let reset_view = cx.weak_entity();
        let reset_btn = Button::tonal(
            "settings-reset-defaults",
            rust_i18n::t!("settings.maintenance.updates_reset.reset_defaults_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .tone(SemanticTone::Danger)
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .on_activate(move |window, cx| {
            let _ = reset_view.update(cx, |this, cx| {
                this.request_reset_default_settings(window, cx);
            });
        });

        let reset_row = setting_action_item(
            "settings-reset-defaults-row",
            rust_i18n::t!("settings.maintenance.updates_reset.reset_defaults_title").into_owned(),
            None,
            reset_btn,
            &tokens,
        );

        let section = ListSection::segmented("settings-maintenance-backup-list")
            .item(local_row)
            .item(webdav_row)
            .item(import_row)
            .item(safety_snapshots_row)
            .item(reset_row);

        editorial_list_section(
            rust_i18n::t!("settings.category.maintenance").into_owned(),
            None,
            section,
        )
    }

    fn render_logs_and_diagnostics_section(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let retention_days = settings.syncable.log_retention_days;
        let selected_preset = LOG_RETENTION_PRESETS
            .iter()
            .copied()
            .find(|&d| d == retention_days)
            .unwrap_or(7)
            .to_string();

        let retention_view = cx.weak_entity();
        let retention_tile = setting_choice_tile(
            "settings-log-retention",
            rust_i18n::t!("settings.maintenance.logs_dirs.retention_label").into_owned(),
            LOG_RETENTION_PRESETS.iter().map(|&days| {
                let label = if days == 0 {
                    rust_i18n::t!("settings.maintenance.logs_dirs.retention_off").into_owned()
                } else {
                    rust_i18n::t!("settings.maintenance.logs_dirs.retention_days", days = days)
                        .into_owned()
                };
                ChoiceOption::new(days.to_string(), label)
            }),
            selected_preset,
            &tokens,
            move |selected, window, cx| {
                if let Ok(days) = selected.parse::<u32>() {
                    let _ = retention_view.update(cx, |this, cx| {
                        this.apply_log_retention_days(days, window, cx);
                    });
                }
            },
        );

        let cleanup_view = cx.weak_entity();
        let cleanup_btn = Button::tonal(
            "settings-cleanup-logs-now",
            rust_i18n::t!("settings.maintenance.logs_dirs.cleanup_now_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::DELETE_SWEEP))
        .on_activate(move |window, cx| {
            let _ = cleanup_view.update(cx, |this, cx| {
                this.cleanup_logs_now(window, cx);
            });
        });

        let data_view = cx.weak_entity();
        let open_data_btn = Button::text(
            "settings-open-data-dir",
            rust_i18n::t!("settings.maintenance.logs_dirs.open_data_dir").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::FOLDER_OPEN))
        .on_activate(move |window, cx| {
            let _ = data_view.update(cx, |this, cx| {
                this.open_app_directory(AppDirKind::Data, window, cx);
            });
        });

        let logs_view = cx.weak_entity();
        let open_logs_btn = Button::text(
            "settings-open-logs-dir",
            rust_i18n::t!("settings.maintenance.logs_dirs.open_logs_dir").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::FOLDER_OPEN))
        .on_activate(move |window, cx| {
            let _ = logs_view.update(cx, |this, cx| {
                this.open_app_directory(AppDirKind::Logs, window, cx);
            });
        });

        let runtime_view = cx.weak_entity();
        let open_runtime_btn = Button::text(
            "settings-open-runtime-dir",
            rust_i18n::t!("settings.maintenance.logs_dirs.open_runtime_dir").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::FOLDER_OPEN))
        .on_activate(move |window, cx| {
            let _ = runtime_view.update(cx, |this, cx| {
                this.open_app_directory(AppDirKind::Runtime, window, cx);
            });
        });

        let check_view = cx.weak_entity();
        let check = Button::tonal(
            "settings-network-check",
            rust_i18n::t!("settings.maintenance.network_check.title").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::LAN))
        .on_activate(move |window, cx| {
            let _ = check_view.update(cx, |this, cx| {
                this.open_network_check_sheet(window, cx);
            });
        });
        let preview_view = cx.weak_entity();
        let preview_btn = Button::tonal(
            "settings-diagnostics-preview",
            rust_i18n::t!("settings.maintenance.diagnostics.preview_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::DESCRIPTION))
        .on_activate(move |window, cx| {
            let _ = preview_view.update(cx, |this, cx| {
                let _ = this.open_diagnostic_preview_sheet(window, cx);
            });
        });

        let export_view = cx.weak_entity();
        let export_busy = self.maintenance.diagnostics_exporting;
        let export_btn = Button::tonal(
            "settings-diagnostics-export",
            rust_i18n::t!("settings.maintenance.diagnostics.export_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::DOWNLOAD))
        .loading(export_busy)
        .on_activate(move |window, cx| {
            let _ = export_view.update(cx, |this, cx| {
                this.export_diagnostic_bundle(window, cx);
            });
        });

        let diagnostics_row = setting_action_item(
            "settings-diagnostics-row",
            rust_i18n::t!("settings.maintenance.diagnostics.title").into_owned(),
            None,
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(self.target(super::Field::NetworkCheck, check))
                .child(self.target(super::Field::Diagnostics, preview_btn))
                .child(export_btn),
            &tokens,
        );

        let section = ListSection::segmented("settings-maintenance-logs-list")
            .item(self.target_choice(super::Field::Retention, retention_tile))
            .item(setting_content_item(
                "settings-logs-dirs-actions-row",
                rust_i18n::t!("settings.maintenance.logs_dirs.title").into_owned(),
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(cleanup_btn)
                    .child(open_data_btn)
                    .child(open_logs_btn)
                    .child(open_runtime_btn),
                &tokens,
            ))
            .item(diagnostics_row);

        editorial_list_section(
            rust_i18n::t!("settings.maintenance.logs_dirs.title").into_owned(),
            None,
            section,
        )
    }

    fn render_about_section(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let update_state = self.store.read(cx).runtime().update.clone();
        let latest_result = update_state
            .latest
            .as_ref()
            .or(self.maintenance.update_check_result.as_ref());
        let is_checking = self.maintenance.checking_updates
            || matches!(update_state.stage, UpdateStage::Checking);
        let auto_check_updates = settings.local.auto_check_updates;
        let has_available_update = latest_result.is_some_and(|r| r.has_update);

        let version_badge = TonalPill::new(
            rust_i18n::t!(
                "settings.maintenance.about.version_badge",
                version = env!("CARGO_PKG_VERSION")
            )
            .into_owned(),
        )
        .tone(TonalPillTone::Secondary);

        let status_pill: Option<TonalPill> = match &update_state.stage {
            UpdateStage::Downloading {
                downloaded_bytes,
                total_bytes,
            } => {
                let pct = total_bytes
                    .filter(|&t| t > 0)
                    .map(|t| ((*downloaded_bytes as f64 / t as f64) * 100.0).round() as u32)
                    .unwrap_or(0);
                Some(
                    TonalPill::new(
                        rust_i18n::t!(
                            "settings.maintenance.about.downloading_badge",
                            percent = pct
                        )
                        .into_owned(),
                    )
                    .tone(TonalPillTone::Primary),
                )
            }
            UpdateStage::ReadyToInstall { .. } => Some(
                TonalPill::new(
                    rust_i18n::t!("settings.maintenance.about.ready_to_install_badge").into_owned(),
                )
                .tone(TonalPillTone::Success)
                .leading_dot(true),
            ),
            _ => latest_result.map(|result| {
                if result.has_update {
                    TonalPill::new(
                        rust_i18n::t!(
                            "settings.maintenance.updates_reset.update_available_title",
                            latest = result.latest_version.as_str()
                        )
                        .into_owned(),
                    )
                    .tone(TonalPillTone::Primary)
                    .leading_dot(true)
                } else {
                    TonalPill::new(
                        rust_i18n::t!("settings.maintenance.updates_reset.up_to_date_title")
                            .into_owned(),
                    )
                    .tone(TonalPillTone::Success)
                    .leading_icon(symbol_icon(Symbol::CHECK).size(px(14.0)))
                }
            }),
        };

        let mut identity_meta = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .min_w_0()
            .child(
                Text::title_large(
                    rust_i18n::t!("settings.maintenance.about.app_name").into_owned(),
                )
                .emphasized(true)
                .color(ColorRole::OnSurface),
            )
            .child(version_badge);
        if let Some(pill) = status_pill {
            identity_meta = identity_meta.child(pill);
        }

        let check_view = cx.weak_entity();
        let check_label =
            rust_i18n::t!("settings.maintenance.about.check_updates_btn").into_owned();
        let check_btn = if has_available_update {
            Button::text("settings-check-updates", check_label)
        } else {
            Button::tonal("settings-check-updates", check_label)
        }
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::REFRESH))
        .loading(is_checking)
        .on_activate(move |window, cx| {
            let _ = check_view.update(cx, |this, cx| {
                this.check_for_updates(window, cx);
            });
        });

        let mut trailing_actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(check_btn);

        if let Some(result) = latest_result
            && result.has_update
        {
            let view_update_ent = cx.weak_entity();
            trailing_actions = trailing_actions.child(
                Button::filled(
                    "settings-view-update-dialog",
                    rust_i18n::t!(
                        "settings.maintenance.about.view_update_btn",
                        latest = result.latest_version.as_str()
                    )
                    .into_owned(),
                )
                .size(ControlSize::Small)
                .leading_icon(symbol_icon(Symbol::SYSTEM_UPDATE_ALT))
                .on_activate(move |window, cx| {
                    let _ = view_update_ent.update(cx, |this, cx| {
                        this.open_update_changelog_dialog(window, cx);
                    });
                }),
            );
        }

        let brand_emblem = SoftBurstEmblem::new("settings-about-emblem")
            .size(px(52.0))
            .breathing(false)
            .container_color(tokens.primary_container)
            .center_content(
                VerveLogoMark::new()
                    .id("settings-about-logo-mark")
                    .size(px(30.0)),
            );

        let brand_row = setting_content_item(
            "settings-about-brand-row",
            rust_i18n::t!("settings.maintenance.about.app_name").into_owned(),
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(14.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(14.0))
                        .min_w_0()
                        .child(brand_emblem)
                        .child(identity_meta),
                )
                .child(div().flex_none().child(trailing_actions)),
            &tokens,
        );

        let auto_check_view = cx.weak_entity();
        let auto_check_row = setting_switch_tile(
            "settings-auto-check-updates",
            rust_i18n::t!("settings.maintenance.about.auto_check_updates").into_owned(),
            auto_check_updates,
            false,
            &tokens,
            move |enabled, _, cx| {
                let _ = auto_check_view.update(cx, |this, _| {
                    this.toggle_auto_check_updates(enabled);
                });
            },
        );

        let repo_commands = self.commands.clone();
        let repo_btn = Button::text(
            "settings-about-github-repo",
            rust_i18n::t!("settings.maintenance.about.repo_short").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(github_icon())
        .trailing_icon(symbol_icon(Symbol::OPEN_IN_NEW))
        .on_activate(move |_, _| {
            if let Err(err) = open_path_or_url_in_os(DEFAULT_GITHUB_REPO_URL) {
                repo_commands.notify_error(err.to_string());
            }
        });

        let repo_row = setting_action_item(
            "settings-about-repo-row",
            rust_i18n::t!("settings.maintenance.about.repo_label").into_owned(),
            None,
            repo_btn,
            &tokens,
        );

        let section = ListSection::segmented("settings-about-list")
            .item(brand_row)
            .item(self.target_switch(super::Field::AutoUpdate, auto_check_row))
            .item(repo_row);

        editorial_list_section(
            rust_i18n::t!("settings.maintenance.about.title").into_owned(),
            None,
            section,
        )
    }
}
