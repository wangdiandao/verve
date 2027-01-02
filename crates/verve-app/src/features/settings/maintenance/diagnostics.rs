use crate::features::settings::diagnostics_sheet::DiagnosticPreviewSheet;
use crate::features::settings::validators::{AppDirKind, open_path_or_url_in_os};
use crate::features::settings::{
    Field, SettingsView, editorial_list_section, setting_action_item, setting_choice_tile,
    setting_content_item,
};
use crate::shell::SideSheetSpec;
use crate::shell::nav::symbol_icon;
use gpui::{AppContext, Context, Entity, IntoElement, ParentElement, Styled, Window, div, px};
use gpui_material::{Button, ChoiceOption, ControlSize, ListSection};
use gpui_material_symbols::Symbol;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use verve_core::SettingsSlice;
use verve_ui_kit::theme_tokens;

const LOG_RETENTION_PRESETS: [u32; 5] = [0, 3, 7, 14, 30];

impl SettingsView {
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
        let sheet = cx.new(|cx| {
            crate::features::settings::network_check::NetworkCheck::new(commands, window, cx)
        });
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

    pub(super) fn render_logs_and_diagnostics_section(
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
                .child(self.target(Field::NetworkCheck, check))
                .child(self.target(Field::Diagnostics, preview_btn))
                .child(export_btn),
            &tokens,
        );

        let section = ListSection::segmented("settings-maintenance-logs-list")
            .item(self.target_choice(Field::Retention, retention_tile))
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
}
