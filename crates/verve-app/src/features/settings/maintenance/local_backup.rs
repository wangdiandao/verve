mod schedule;
use crate::features::settings::{
    SettingsView, editorial_secure_field, editorial_text_field, tonal_banner, validation_error_pill,
};
use crate::shell::SideSheetSpec;
use crate::shell::nav::symbol_icon;
use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, PathPromptOptions,
    Render, SharedString, Styled, Subscription, Window, div, px,
};
use gpui_material::{Button, ControlSize, SemanticTone};
use gpui_material_symbols::Symbol;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use verve_ui_kit::{
    SegmentedGroup, SegmentedRow, SheetBody, SheetFooter, format_bytes, format_unix_datetime,
    theme_tokens,
};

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

impl SettingsView {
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
        crate::features::settings::restore_review::open(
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
}
