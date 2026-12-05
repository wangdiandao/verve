//! Scoped side sheet importing data from Clash Verge Rev: scans CVR's data directory into a
//! read-only plan, lets the user pick independent parts, backs up Verve's data, and applies.

use std::collections::BTreeSet;
use std::path::PathBuf;

use gpui::{
    AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    PathPromptOptions, Render, ScrollHandle, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use gpui_material::{
    Banner, Button, ControlSize, SemanticTone, TextField, TextFieldState, TextFieldVariant,
};
use gpui_material_symbols::Symbol;
use verve_core::config::ProfileSource;
use verve_core::{
    CvrImportNote, CvrImportPart, CvrImportPlan, CvrImportReport, default_cvr_data_dir,
};
use verve_ui_kit::{SectionCard, SheetBody, SheetFooter, SwitchGroup, SwitchRow, theme_tokens};

use super::SettingsView;
use super::validators::open_path_or_url_in_os;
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

    fn render_parts(&self, plan: &CvrImportPlan, cx: &mut Context<Self>) -> impl IntoElement {
        let mut group = SwitchGroup::new();
        for part in plan.available_parts() {
            let weak = cx.weak_entity();
            let row = SwitchRow::new(
                format!("cvr-import-part-{}", part_id(part)),
                part_label(part),
                self.selected.contains(&part),
            )
            .subtitle(part_summary(plan, part))
            .disabled(self.applying)
            .on_change(move |on, _, cx| {
                let _ = weak.update(cx, |this, cx| this.set_part_selected(part, on, cx));
            });
            group = group.row(row);
        }
        group
    }

    fn render_report(&self, report: &CvrImportReport, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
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
            Button::outlined(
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

        let mut card = SectionCard::new()
            .title(rust_i18n::t!("settings.maintenance.cvr_import.report_title").into_owned())
            .header_trailing(open_backup);
        if !applied.is_empty() {
            card = card.child(
                Banner::new(
                    "cvr-import-applied",
                    rust_i18n::t!(
                        "settings.maintenance.cvr_import.applied",
                        parts = applied.as_str()
                    )
                    .into_owned(),
                )
                .tone(SemanticTone::Success),
            );
        }
        for (idx, (part, error)) in report.failed.iter().enumerate() {
            card = card.child(
                Banner::new(
                    format!("cvr-import-failed-{idx}"),
                    rust_i18n::t!(
                        "settings.maintenance.cvr_import.failed",
                        part = part_label(*part),
                        error = error.as_str()
                    )
                    .into_owned(),
                )
                .tone(SemanticTone::Danger),
            );
        }
        card.child(
            div().text_xs().text_color(tokens.on_surface_variant).child(
                rust_i18n::t!(
                    "settings.maintenance.cvr_import.backup_at",
                    path = backup.as_str()
                )
                .into_owned(),
            ),
        )
        .child(render_notes("cvr-import-report-notes", &report.notes, cx))
    }
}

impl Render for CvrImportSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);

        let dir_field = TextField::outlined(
            "cvr-import-dir",
            rust_i18n::t!("settings.maintenance.cvr_import.dir_label").into_owned(),
            &self.dir_input,
        )
        .variant(TextFieldVariant::Outlined);

        let browse_view = cx.weak_entity();
        let browse_btn = Button::outlined(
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
        let scan_btn = Button::tonal(
            "cvr-import-scan",
            rust_i18n::t!("settings.maintenance.cvr_import.scan_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::SEARCH))
        .loading(self.scanning)
        .disabled(self.applying)
        .on_activate(move |window, cx| {
            let _ = scan_view.update(cx, |this, cx| this.scan(window, cx));
        });

        let mut body = SheetBody::new()
            .child(
                div()
                    .text_sm()
                    .text_color(tokens.on_surface_variant)
                    .child(rust_i18n::t!("settings.maintenance.cvr_import.intro").into_owned()),
            )
            .child(dir_field)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(browse_btn)
                    .child(scan_btn),
            );
        if let Some(error) = self.error.clone() {
            body = body.child(Banner::new("cvr-import-error", error).tone(SemanticTone::Danger));
        }
        if let Some(plan) = self.plan.clone() {
            if plan.available_parts().is_empty() {
                body = body.child(
                    Banner::new(
                        "cvr-import-nothing",
                        rust_i18n::t!("settings.maintenance.cvr_import.nothing").into_owned(),
                    )
                    .tone(SemanticTone::Info),
                );
            } else {
                body = body.child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.on_surface)
                        .child(
                            rust_i18n::t!("settings.maintenance.cvr_import.parts_title")
                                .into_owned(),
                        ),
                );
                body = body.child(self.render_parts(&plan, cx));
            }
            body = body.child(render_notes("cvr-import-plan-notes", &plan.notes, cx));
        }
        if let Some(report) = self.report.clone() {
            body = body.child(self.render_report(&report, cx));
        }

        let apply_view = cx.weak_entity();
        let apply_btn = Button::filled(
            "cvr-import-apply",
            rust_i18n::t!("settings.maintenance.cvr_import.apply_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::MOVE_TO_INBOX))
        .loading(self.applying)
        .disabled(self.plan.is_none() || self.selected.is_empty())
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
                    .id("cvr-import-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(body),
            )
            .child(
                SheetFooter::new()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child(
                                rust_i18n::t!("settings.maintenance.cvr_import.backup_hint")
                                    .into_owned(),
                            ),
                    )
                    .child(apply_btn),
            )
    }
}

fn render_notes(
    id: &'static str,
    notes: &[CvrImportNote],
    cx: &mut Context<CvrImportSheet>,
) -> impl IntoElement {
    let tokens = theme_tokens(cx);
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap(px(4.0))
        .when(!notes.is_empty(), |el| {
            el.child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.on_surface)
                    .child(
                        rust_i18n::t!("settings.maintenance.cvr_import.notes_title").into_owned(),
                    ),
            )
        })
        .children(notes.iter().map(|note| {
            div()
                .text_xs()
                .text_color(tokens.on_surface_variant)
                .child(format!("• {}", note_text(note)))
        }))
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
                items.push("Merge");
            }
            if plan.global_script.is_some() {
                items.push("Script");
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

    pub(super) fn render_cvr_import_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
        SectionCard::new()
            .title(rust_i18n::t!("settings.maintenance.cvr_import.title").into_owned())
            .header_trailing(open_btn)
    }
}
