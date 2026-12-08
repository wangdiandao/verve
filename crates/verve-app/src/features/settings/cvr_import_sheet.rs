//! Scoped side sheet importing data from Clash Verge Rev: scans CVR's data directory into a
//! read-only plan, lets the user pick independent parts, backs up Verve's data, and applies.

use std::collections::BTreeSet;
use std::path::PathBuf;

use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, PathPromptOptions,
    Render, ScrollHandle, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_material::theme::ColorRole;
use gpui_material::{Button, ControlSize, SemanticTone, Switch, Text, TextFieldState};
use gpui_material_symbols::Symbol;
use verve_core::config::ProfileSource;
use verve_core::{
    CvrImportNote, CvrImportPart, CvrImportPlan, CvrImportReport, default_cvr_data_dir,
};
use verve_ui_kit::{
    EditorialHeader, EmptyCanvas, MorphLoader, OverlayScrollbar, SegmentedGroup, SegmentedRow,
    SheetBody, SheetFooter, TonalPill, TonalPillTone, theme_tokens,
};

use super::validators::open_path_or_url_in_os;
use super::{
    SettingsView, editorial_text_field, setting_action_row, settings_section, tonal_banner,
};
use crate::bridge::CommandDispatcher;
use crate::shell::SideSheetSpec;
use crate::shell::nav::symbol_icon;

/// Side sheet for importing profiles, overrides, DNS, and settings from Clash Verge Rev.
pub struct CvrImportSheet {
    commands: CommandDispatcher,
    dir_input: Entity<TextFieldState>,
    plan: Option<CvrImportPlan>,
    selected: BTreeSet<CvrImportPart>,
    scanning: bool,
    /// Incremented per scan so a slower, older scan never overwrites a newer result.
    scan_generation: u64,
    applying: bool,
    error: Option<String>,
    report: Option<CvrImportReport>,
    scroll: ScrollHandle,
}

impl CvrImportSheet {
    /// Creates the sheet pre-filled with CVR's default data directory.
    ///
    /// Nothing is read until the user presses Scan (or picks a folder).
    pub fn new(commands: CommandDispatcher, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let default_dir = default_cvr_data_dir();
        let initial = default_dir
            .as_ref()
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dir_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .default_value(initial)
                .placeholder(
                    rust_i18n::t!("settings.maintenance.cvr_import.dir_placeholder").into_owned(),
                )
        });
        Self {
            commands,
            dir_input,
            plan: None,
            selected: BTreeSet::new(),
            scanning: false,
            applying: false,
            error: None,
            report: None,
            scan_generation: 0,
            scroll: ScrollHandle::new(),
        }
    }

    /// Plan read by the last scan, if any.
    pub fn plan(&self) -> Option<&CvrImportPlan> {
        self.plan.as_ref()
    }

    /// Parts currently selected for import.
    pub fn selected_parts(&self) -> &BTreeSet<CvrImportPart> {
        &self.selected
    }

    /// Report of the last import, if any.
    pub fn report(&self) -> Option<&CvrImportReport> {
        self.report.as_ref()
    }

    /// Last scan or import error.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Replaces the directory field (used by tests and the folder picker).
    pub fn set_dir(&mut self, dir: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = dir.to_owned();
        self.dir_input.update(cx, |state, cx| {
            state.set_value(value, window, cx);
        });
    }

    /// Selects or deselects one part.
    pub fn set_part_selected(
        &mut self,
        part: CvrImportPart,
        selected: bool,
        cx: &mut Context<Self>,
    ) {
        if selected {
            self.selected.insert(part);
        } else {
            self.selected.remove(&part);
        }
        cx.notify();
    }

    fn dir(&self, cx: &Context<Self>) -> Option<PathBuf> {
        let raw = self.dir_input.read(cx).value().trim().to_owned();
        (!raw.is_empty()).then(|| PathBuf::from(raw))
    }

    /// Reads the directory in the field into a read-only plan.
    pub fn scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scanning = true;
        self.error = None;
        self.report = None;
        self.scan_generation += 1;
        let generation = self.scan_generation;
        cx.notify();
        let dir = self.dir(cx);
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_plan_cvr_import(dir).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if generation != this.scan_generation {
                            return;
                        }
                        this.scanning = false;
                        match res {
                            Ok(plan) => {
                                this.selected = plan.available_parts().into_iter().collect();
                                this.plan = Some(plan);
                            }
                            Err(err) => {
                                this.plan = None;
                                this.selected.clear();
                                this.error = Some(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    /// Backs up Verve's data and applies the selected parts of the scanned plan.
    pub fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.plan.clone() else {
            return;
        };
        if self.selected.is_empty() || self.applying {
            return;
        }
        self.applying = true;
        self.error = None;
        cx.notify();
        let parts = self.selected.clone();
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_apply_cvr_import(plan, parts).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.applying = false;
                        match res {
                            Ok(report) => {
                                let message = if report.failed.is_empty() {
                                    rust_i18n::t!("settings.maintenance.cvr_import.done_toast")
                                        .into_owned()
                                } else {
                                    rust_i18n::t!(
                                        "settings.maintenance.cvr_import.partial_toast",
                                        count = report.failed.len()
                                    )
                                    .into_owned()
                                };
                                this.commands.notify_info(message);
                                this.plan = None;
                                this.selected.clear();
                                this.report = Some(report);
                            }
                            Err(err) => this.error = Some(err.to_string()),
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let Ok(Ok(Some(paths))) = receiver.await else {
                    return;
                };
                let Some(path) = paths.into_iter().next() else {
                    return;
                };
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.set_dir(&path.to_string_lossy(), window, cx);
                        this.scan(window, cx);
                    });
                });
            })
            .detach();
    }

    fn render_parts(&self, plan: &CvrImportPlan, cx: &mut Context<Self>) -> SegmentedGroup {
        let mut group = SegmentedGroup::new();
        for part in plan.available_parts() {
            let weak = cx.weak_entity();
            let label = part_label(part);
            let summary = part_summary(plan, part);
            let checked = self.selected.contains(&part);
            let sw = Switch::new(
                format!("cvr-import-part-{}", part_id(part)),
                label.clone(),
                checked,
            )
            .show_label(false)
            .disabled(self.applying)
            .checked_icon(symbol_icon(Symbol::CHECK).size(px(14.0)))
            .on_change(move |on, _, cx| {
                let _ = weak.update(cx, |this, cx| this.set_part_selected(part, on, cx));
            });

            let mut left = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    Text::title_small(label)
                        .emphasized(true)
                        .color(ColorRole::OnSurface),
                );
            if !summary.is_empty() {
                left = left.child(div().flex().flex_row().flex_wrap().child(
                    TonalPill::new(summary).tone(if checked {
                        TonalPillTone::Secondary
                    } else {
                        TonalPillTone::Neutral
                    }),
                ));
            }

            group = group.row(
                SegmentedRow::new().child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(left)
                        .child(div().flex_none().child(sw)),
                ),
            );
        }
        group
    }

    fn render_report(&self, report: &CvrImportReport, cx: &mut Context<Self>) -> impl IntoElement {
        let applied = report
            .applied
            .iter()
            .map(|part| part_label(*part))
            .collect::<Vec<_>>()
            .join(" · ");
        let backup = report.backup_dir.to_string_lossy().into_owned();
        let open_backup = {
            let commands = self.commands.clone();
            let backup = backup.clone();
            Button::tonal(
                "cvr-import-open-backup",
                rust_i18n::t!("settings.maintenance.cvr_import.open_backup_btn").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::FOLDER_OPEN))
            .on_activate(move |_, _| {
                if let Err(err) = open_path_or_url_in_os(&backup) {
                    commands.notify_error(err.to_string());
                }
            })
        };

        let mut group = SegmentedGroup::new();
        if !applied.is_empty() {
            group = group.row(
                SegmentedRow::new().child(
                    tonal_banner(
                        "cvr-import-applied",
                        rust_i18n::t!(
                            "settings.maintenance.cvr_import.applied",
                            parts = applied.as_str()
                        )
                        .into_owned(),
                        SemanticTone::Success,
                    )
                    .icon(symbol_icon(Symbol::CHECK_CIRCLE)),
                ),
            );
        }
        for (idx, (part, error)) in report.failed.iter().enumerate() {
            group = group.row(
                SegmentedRow::new().child(
                    tonal_banner(
                        format!("cvr-import-failed-{idx}"),
                        rust_i18n::t!(
                            "settings.maintenance.cvr_import.failed",
                            part = part_label(*part),
                            error = error.as_str()
                        )
                        .into_owned(),
                        SemanticTone::Danger,
                    )
                    .icon(symbol_icon(Symbol::ERROR)),
                ),
            );
        }
        group = group.row(
            SegmentedRow::new().child(
                Text::body_small(
                    rust_i18n::t!(
                        "settings.maintenance.cvr_import.backup_at",
                        path = backup.as_str()
                    )
                    .into_owned(),
                )
                .color(ColorRole::OnSurfaceVariant)
                .wrap(),
            ),
        );

        let mut col = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(settings_section(
                rust_i18n::t!("settings.maintenance.cvr_import.report_title").into_owned(),
                Some(open_backup.into_any_element()),
                group,
            ));

        if !report.notes.is_empty() {
            col = col.child(render_notes("cvr-import-report-notes", &report.notes, cx));
        }
        col
    }
}

impl Render for CvrImportSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let dir_field = editorial_text_field(
            "cvr-import-dir",
            rust_i18n::t!("settings.maintenance.cvr_import.dir_label").into_owned(),
            &self.dir_input,
            &tokens,
        );

        let browse_view = cx.weak_entity();
        let browse_btn = Button::tonal(
            "cvr-import-browse",
            rust_i18n::t!("settings.maintenance.cvr_import.browse_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::FOLDER_OPEN))
        .disabled(self.applying)
        .on_activate(move |window, cx| {
            let _ = browse_view.update(cx, |this, cx| this.browse(window, cx));
        });

        let scan_view = cx.weak_entity();
        let scan_label = rust_i18n::t!("settings.maintenance.cvr_import.scan_btn").into_owned();
        let scan_busy = self.scanning;
        let scan_btn = Button::filled("cvr-import-scan", scan_label.clone())
            .size(ControlSize::Small)
            .leading_icon(if scan_busy {
                MorphLoader::new("cvr-import-scan-loader", scan_label)
                    .size(px(16.0))
                    .color(tokens.on_primary)
                    .into_any_element()
            } else {
                symbol_icon(Symbol::SEARCH).into_any_element()
            })
            .disabled(scan_busy || self.applying)
            .on_activate(move |window, cx| {
                let _ = scan_view.update(cx, |this, cx| this.scan(window, cx));
            });

        let dir_group = SegmentedGroup::new()
            .row(SegmentedRow::new().child(dir_field))
            .row(
                SegmentedRow::new().child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(browse_btn)
                        .child(scan_btn),
                ),
            );

        let mut body = SheetBody::new().child(dir_group);

        if let Some(error) = self.error.clone() {
            body = body.child(
                tonal_banner("cvr-import-error", error, SemanticTone::Danger)
                    .icon(symbol_icon(Symbol::ERROR)),
            );
        }

        if let Some(plan) = self.plan.clone() {
            if plan.available_parts().is_empty() {
                body = body.child(
                    EmptyCanvas::new(
                        rust_i18n::t!("settings.maintenance.cvr_import.nothing").into_owned(),
                    )
                    .icon(symbol_icon(Symbol::FOLDER_OPEN).size(px(28.0))),
                );
            } else {
                body = body.child(settings_section(
                    rust_i18n::t!("settings.maintenance.cvr_import.parts_title").into_owned(),
                    Some(
                        TonalPill::new(format!(
                            "{}/{}",
                            self.selected.len(),
                            plan.available_parts().len()
                        ))
                        .tone(TonalPillTone::Primary)
                        .into_any_element(),
                    ),
                    self.render_parts(&plan, cx),
                ));
            }
            if !plan.notes.is_empty() {
                body = body.child(render_notes("cvr-import-plan-notes", &plan.notes, cx));
            }
        }

        if let Some(report) = self.report.clone() {
            body = body.child(self.render_report(&report, cx));
        }

        let apply_view = cx.weak_entity();
        let apply_label = rust_i18n::t!("settings.maintenance.cvr_import.apply_btn").into_owned();
        let apply_busy = self.applying;
        let apply_btn = Button::filled("cvr-import-apply", apply_label.clone())
            .size(ControlSize::Small)
            .leading_icon(if apply_busy {
                MorphLoader::new("cvr-import-apply-loader", apply_label)
                    .size(px(16.0))
                    .color(tokens.on_primary)
                    .into_any_element()
            } else {
                symbol_icon(Symbol::MOVE_TO_INBOX).into_any_element()
            })
            .disabled(apply_busy || self.plan.is_none() || self.selected.is_empty())
            .on_activate(move |window, cx| {
                let _ = apply_view.update(cx, |this, cx| this.apply(window, cx));
            });

        div()
            .id("settings-cvr-import-sheet")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("cvr-import-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(body),
                    )
                    .child(OverlayScrollbar::vertical(&self.scroll).id("cvr-import-scrollbar")),
            )
            .child(SheetFooter::new().child(apply_btn))
    }
}

fn render_notes(
    id: &'static str,
    notes: &[CvrImportNote],
    _cx: &mut Context<CvrImportSheet>,
) -> impl IntoElement {
    let group = SegmentedGroup::new().rows(notes.iter().map(|note| {
        SegmentedRow::new().padding_y(px(10.0)).child(
            Text::body_small(note_text(note))
                .color(ColorRole::OnSurface)
                .wrap(),
        )
    }));

    div()
        .id(id)
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div().px(px(4.0)).child(
                EditorialHeader::new(
                    rust_i18n::t!("settings.maintenance.cvr_import.notes_title").into_owned(),
                )
                .section(),
            ),
        )
        .child(group)
}

fn part_id(part: CvrImportPart) -> &'static str {
    match part {
        CvrImportPart::Profiles => "profiles",
        CvrImportPart::GlobalOverrides => "global-overrides",
        CvrImportPart::Dns => "dns",
        CvrImportPart::Network => "network",
        CvrImportPart::Preferences => "preferences",
    }
}

/// Localized name of an import part.
pub fn part_label(part: CvrImportPart) -> String {
    let key = match part {
        CvrImportPart::Profiles => "settings.maintenance.cvr_import.part.profiles",
        CvrImportPart::GlobalOverrides => "settings.maintenance.cvr_import.part.global_overrides",
        CvrImportPart::Dns => "settings.maintenance.cvr_import.part.dns",
        CvrImportPart::Network => "settings.maintenance.cvr_import.part.network",
        CvrImportPart::Preferences => "settings.maintenance.cvr_import.part.preferences",
    };
    rust_i18n::t!(key).into_owned()
}

/// One-line localized summary of what a part would import.
pub fn part_summary(plan: &CvrImportPlan, part: CvrImportPart) -> String {
    match part {
        CvrImportPart::Profiles => {
            let remote = plan
                .profiles
                .iter()
                .filter(|p| matches!(p.source, ProfileSource::Remote { .. }))
                .count();
            let names = plan
                .profiles
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            rust_i18n::t!(
                "settings.maintenance.cvr_import.summary.profiles",
                remote = remote,
                local = plan.profiles.len() - remote,
                names = names.as_str()
            )
            .into_owned()
        }
        CvrImportPart::GlobalOverrides => {
            let mut items = Vec::new();
            if plan.global_merge.is_some() {
                items.push(
                    rust_i18n::t!("settings.maintenance.cvr_import.summary.global_merge")
                        .into_owned(),
                );
            }
            if plan.global_script.is_some() {
                items.push(
                    rust_i18n::t!("settings.maintenance.cvr_import.summary.global_script")
                        .into_owned(),
                );
            }
            items.join(" + ")
        }
        CvrImportPart::Dns => {
            let enabled = plan.dns.as_ref().is_some_and(|dns| dns.enabled);
            if enabled {
                rust_i18n::t!("settings.maintenance.cvr_import.summary.dns_on").into_owned()
            } else {
                rust_i18n::t!("settings.maintenance.cvr_import.summary.dns_off").into_owned()
            }
        }
        CvrImportPart::Network => plan.network.as_ref().map_or_else(String::new, |net| {
            rust_i18n::t!(
                "settings.maintenance.cvr_import.summary.network",
                port = net.mixed_port,
                stack = net.tun.stack.as_str(),
                bypass = net.system_proxy_bypass.len()
            )
            .into_owned()
        }),
        CvrImportPart::Preferences => {
            let Some(prefs) = plan.preferences.as_ref() else {
                return String::new();
            };
            let mut items = Vec::new();
            if prefs.theme_mode.is_some() || prefs.theme_seed_color.is_some() {
                items.push(
                    rust_i18n::t!("settings.maintenance.cvr_import.summary.theme").into_owned(),
                );
            }
            if prefs.locale.is_some() {
                items.push(
                    rust_i18n::t!("settings.maintenance.cvr_import.summary.language").into_owned(),
                );
            }
            if prefs.hotkeys.is_some() {
                items.push(
                    rust_i18n::t!("settings.maintenance.cvr_import.summary.hotkeys").into_owned(),
                );
            }
            if prefs.kernel.is_some() {
                items.push(
                    rust_i18n::t!("settings.maintenance.cvr_import.summary.kernel").into_owned(),
                );
            }
            items.join(" · ")
        }
    }
}

/// Localized text of an import note.
pub fn note_text(note: &CvrImportNote) -> String {
    let key = |k: &str| format!("settings.maintenance.cvr_import.note.{k}");
    match note {
        CvrImportNote::UnreadableFile { file, error } => {
            rust_i18n::t!(
                key("unreadable"),
                file = file.as_str(),
                error = error.as_str()
            )
        }
        CvrImportNote::Unparsable { file, error } => {
            rust_i18n::t!(
                key("unparsable"),
                file = file.as_str(),
                error = error.as_str()
            )
        }
        CvrImportNote::LocalProfileSkipped { name } => {
            rust_i18n::t!(key("local_skipped"), name = name.as_str())
        }
        CvrImportNote::RemoteProfileNeedsRefresh { name } => {
            rust_i18n::t!(key("needs_refresh"), name = name.as_str())
        }
        CvrImportNote::ProfileAlreadyPresent { name } => {
            rust_i18n::t!(key("already_present"), name = name.as_str())
        }
        CvrImportNote::SequencesConverted { name } => {
            rust_i18n::t!(key("sequences_converted"), name = name.as_str())
        }
        CvrImportNote::PortKept { port, kept } => {
            rust_i18n::t!(key("port_kept"), port = port, kept = kept)
        }
        CvrImportNote::SwitchesSkipped => rust_i18n::t!(key("switches_skipped")),
        CvrImportNote::UnknownLanguage(language) => {
            rust_i18n::t!(key("unknown_language"), language = language.as_str())
        }
        CvrImportNote::UnmappedHotkey(entry) => {
            rust_i18n::t!(key("unmapped_hotkey"), entry = entry.as_str())
        }
        CvrImportNote::SettingsIgnored(keys) => {
            rust_i18n::t!(key("settings_ignored"), keys = keys.join(", ").as_str())
        }
        CvrImportNote::ActivateFailed(error) => {
            rust_i18n::t!(key("activate_failed"), error = error.as_str())
        }
    }
    .into_owned()
}

impl SettingsView {
    /// Opens the scoped `520px` [`CvrImportSheet`].
    pub fn open_cvr_import_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands.clone();
        let sheet = cx.new(|cx| CvrImportSheet::new(commands, window, cx));
        let spec = SideSheetSpec::new(
            rust_i18n::t!("settings.maintenance.cvr_import.title").into_owned(),
            sheet.into(),
        )
        .width(px(520.0));
        self.shell.open_sheet(spec, window, cx);
    }

    pub(super) fn render_cvr_import_row(&self, cx: &mut Context<Self>) -> SegmentedRow {
        let view = cx.weak_entity();
        let open_btn = Button::tonal(
            "settings-cvr-import-open",
            rust_i18n::t!("settings.maintenance.cvr_import.open_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::MOVE_TO_INBOX))
        .on_activate(move |window, cx| {
            let _ = view.update(cx, |this, cx| this.open_cvr_import_sheet(window, cx));
        });
        setting_action_row(
            rust_i18n::t!("settings.maintenance.cvr_import.title").into_owned(),
            None,
            open_btn,
        )
    }
}
