use crate::features::settings::safety_snapshots_sheet::LocalSafetySnapshotsSheet;
use crate::features::settings::validators::WebDavTestState;
use crate::features::settings::{Field, SettingsView, editorial_list_section, setting_action_item};
use crate::shell::SideSheetSpec;
use crate::shell::nav::symbol_icon;
use gpui::{
    AppContext, Context, InteractiveElement, IntoElement, ParentElement, Styled, Window, div, px,
};
use gpui_material::{Button, ControlSize, ListSection, SemanticTone};
use gpui_material_symbols::Symbol;
use verve_core::{SettingsSlice, WebDavSyncOutcome, WebDavSyncStatus};
use verve_ui_kit::{TonalPill, TonalPillTone, format_unix_datetime, theme_tokens};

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

impl SettingsView {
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

    /// Unified segmented containment stack for Local Encrypted Backup, WebDAV Cloud Sync, and
    /// multi-client migration (full forms open in floating SideSheets).
    pub(super) fn render_backup_and_migration_section(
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
            self.target(Field::Backup, open_local_btn),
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
                .child(self.target(Field::WebDav, config_btn))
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
            safety_actions.child(self.target(Field::SafetySnapshots, browse_snaps_btn));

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
}
