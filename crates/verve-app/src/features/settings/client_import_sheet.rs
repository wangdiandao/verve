//! Scoped side sheet importing data from external Clash/Mihomo clients: scans a client's data
//! directory (or supported `.zip` backup archive) into a read-only plan, lets the user pick
//! independent parts, backs up Verve's data, and applies.

use std::collections::BTreeSet;
use std::path::PathBuf;

use gpui::{
    Anchor, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    PathPromptOptions, Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Window, div, prelude::FluentBuilder, px,
};
use gpui_material::theme::{ColorRole, CornerRole, Density};
use gpui_material::{
    Button, Chip, ControlSize, ListItem, ListSection, Menu, MenuItem, MenuItemStyle, Scrollbar,
    SemanticTone, SwitchTile, Text, TextFieldEvent, TextFieldState, ThemeScope, material_theme,
};
use gpui_material_symbols::Symbol;
use verve_core::config::ProfileSource;
use verve_core::{
    ClientImportNote, ClientImportPart, ClientImportPlan, ClientImportReport, FlClashReference,
    FlClashSource, ImportClient,
};
use verve_ui_kit::{
    EditorialHeader, EmptyCanvas, SegmentedGroup, SegmentedRow, SheetBody, SheetFooter,
    ThemeTokens, TonalPill, TonalPillTone, editorial_menu_style, theme_tokens,
};

use super::validators::open_path_or_url_in_os;
use super::{
    SettingsView, editorial_list_item_colors, editorial_list_section, editorial_text_field,
    setting_action_item, setting_content_item, settings_section, tonal_banner,
};
use crate::bridge::CommandDispatcher;
use crate::shell::SideSheetSpec;
use crate::shell::nav::symbol_icon;

/// Side sheet for importing profiles, overrides, DNS, and settings from an external client.
pub struct ClientImportSheet {
    client: ImportClient,
    commands: CommandDispatcher,
    dir_input: Entity<TextFieldState>,
    plan: Option<ClientImportPlan>,
    selected_profiles: BTreeSet<usize>,
    selection_notes: Vec<ClientImportNote>,
    scanned_path: Option<PathBuf>,
    _dir_changed: Subscription,
    selected: BTreeSet<ClientImportPart>,
    show_routing: bool,
    scanning: bool,
    /// Incremented per scan so a slower, older scan never overwrites a newer result.
    scan_generation: u64,
    applying: bool,
    error: Option<String>,
    report: Option<ClientImportReport>,
    scroll: ScrollHandle,
}

impl ClientImportSheet {
    /// Creates the sheet for `client` pre-filled with its default data directory.
    ///
    /// Nothing is read until the user presses Scan (or picks a folder / backup archive).
    pub fn new(
        client: ImportClient,
        commands: CommandDispatcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial = client
            .default_data_dir()
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_default();
        let placeholder = client.default_path_hint().to_owned();
        let dir_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .default_value(initial)
                .placeholder(placeholder)
        });
        let dir_changed = cx.subscribe(&dir_input, |this, _, event: &TextFieldEvent, cx| {
            if matches!(event, TextFieldEvent::Change) {
                this.invalidate_changed_path(cx);
            }
        });
        Self {
            client,
            selected_profiles: BTreeSet::new(),
            selection_notes: vec![],
            scanned_path: None,
            _dir_changed: dir_changed,
            commands,
            dir_input,
            plan: None,
            selected: BTreeSet::new(),
            show_routing: false,
            scanning: false,
            applying: false,
            error: None,
            report: None,
            scan_generation: 0,
            scroll: ScrollHandle::new(),
        }
    }

    /// External client this sheet is configured to import from.
    pub const fn client(&self) -> ImportClient {
        self.client
    }

    /// Plan read by the last scan, if any.
    pub fn plan(&self) -> Option<&ClientImportPlan> {
        self.plan.as_ref()
    }

    /// Parts currently selected for import.
    pub fn selected_parts(&self) -> &BTreeSet<ClientImportPart> {
        &self.selected
    }

    /// Report of the last import, if any.
    pub fn report(&self) -> Option<&ClientImportReport> {
        self.report.as_ref()
    }

    /// Last scan or import error.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Replaces the source path field (used by tests and the folder / archive pickers).
    pub fn set_dir(&mut self, dir: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.applying {
            return;
        }
        let value = dir.to_owned();
        self.dir_input.update(cx, |state, cx| {
            state.set_value(value, window, cx);
        });
        self.invalidate_changed_path(cx);
    }

    /// Selects or deselects one part.
    pub fn set_part_selected(
        &mut self,
        part: ClientImportPart,
        selected: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(plan) = &self.plan else {
            return;
        };
        if !plan.has_part(part) {
            return;
        }
        if part == ClientImportPart::Profiles {
            self.selected_profiles.clear();
            if selected {
                self.selected_profiles.extend(0..plan.profiles.len());
            }
            self.update_profile_selection(cx);
            return;
        }
        if selected {
            self.selected.insert(part);
        } else {
            self.selected.remove(&part);
        }
        cx.notify();
    }

    /// Selected indices in the current scan, in source order.
    pub fn selected_profiles(&self) -> &BTreeSet<usize> {
        &self.selected_profiles
    }

    /// Set one profile without changing the other import categories.
    pub fn set_profile_selected(&mut self, index: usize, selected: bool, cx: &mut Context<Self>) {
        if self.plan.as_ref().is_none_or(|p| index >= p.profiles.len()) {
            return;
        }
        if selected {
            self.selected_profiles.insert(index);
        } else {
            self.selected_profiles.remove(&index);
        }
        self.update_profile_selection(cx);
    }

    fn set_composition(&mut self, index: usize, on: bool, cx: &mut Context<Self>) {
        if let Some(plan) = self.plan.as_mut()
            && plan.composition_available(index, &self.selected_profiles)
        {
            plan.compositions[index].selected = on;
            self.update_profile_selection(cx);
        }
    }
    fn update_profile_selection(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = &mut self.plan else {
            return;
        };
        if self.selected_profiles.is_empty() {
            self.selected.remove(&ClientImportPart::Profiles);
        } else {
            self.selected.insert(ClientImportPart::Profiles);
        }
        plan.reconcile_compositions(&self.selected_profiles);
        self.selection_notes = plan.selected_profile_notes(&self.selected_profiles);
        self.selection_notes
            .retain(|note| !plan.replaces_skip_note(note));
        cx.notify();
    }

    fn clear_scan(&mut self) {
        self.show_routing = false;
        self.scan_generation += 1;
        self.plan = None;
        self.selected.clear();
        self.selected_profiles.clear();
        self.selection_notes.clear();
        self.report = None;
        self.error = None;
        self.scanning = false;
    }

    fn invalidate_changed_path(&mut self, cx: &mut Context<Self>) {
        if !self.applying && self.dir(cx) != self.scanned_path {
            self.clear_scan();
            cx.notify();
        }
    }

    fn dir(&self, cx: &Context<Self>) -> Option<PathBuf> {
        let raw = self.dir_input.read(cx).value().trim().to_owned();
        (!raw.is_empty()).then(|| PathBuf::from(raw))
    }

    /// Reads the directory or archive in the field into a read-only plan.
    pub fn scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.applying {
            return;
        }
        self.clear_scan();
        self.scanning = true;
        self.scanned_path = self.dir(cx);
        let generation = self.scan_generation;
        cx.notify();
        let client = self.client;
        let dir = self.scanned_path.clone();
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_plan_client_import(client, dir).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if generation != this.scan_generation || this.dir(cx) != this.scanned_path {
                            return;
                        }
                        this.scanning = false;
                        match res {
                            Ok(plan) => {
                                this.selected = plan.available_parts().into_iter().collect();
                                this.selected_profiles.extend(0..plan.profiles.len());
                                this.selection_notes = plan.notes.clone();
                                this.plan = Some(plan);
                            }
                            Err(err) => {
                                this.plan = None;
                                this.selected.clear();
                                this.error = Some(crate::i18n::localize_core_error(&err));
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
        self.invalidate_changed_path(cx);
        if self.selected.is_empty() || self.applying || self.scanning {
            return;
        }
        let Some(plan) = self.plan.take() else {
            return;
        };
        let plan = plan.select_profiles(&self.selected_profiles);
        let parts = std::mem::take(&mut self.selected);
        self.selected_profiles.clear();
        self.selection_notes.clear();
        self.applying = true;
        self.error = None;
        cx.notify();
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_apply_client_import(plan, parts).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.applying = false;
                        match res {
                            Ok(report) => {
                                let client_name = report.client.display_name();
                                let message = if report.failed.is_empty() {
                                    rust_i18n::t!(
                                        "settings.maintenance.client_import.done_toast",
                                        client = client_name
                                    )
                                    .into_owned()
                                } else {
                                    rust_i18n::t!(
                                        "settings.maintenance.client_import.partial_toast",
                                        client = client_name,
                                        count = report.failed.len()
                                    )
                                    .into_owned()
                                };
                                this.commands.notify_info(message);
                                this.plan = None;
                                this.selected.clear();
                                this.report = Some(report);
                            }
                            Err(err) => this.error = Some(crate::i18n::localize_core_error(&err)),
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt: SharedString = rust_i18n::t!(
            "settings.maintenance.client_import.browse_dir_prompt",
            client = self.client.display_name()
        )
        .into_owned()
        .into();
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt),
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

    fn browse_zip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt: SharedString = rust_i18n::t!(
            "settings.maintenance.client_import.browse_zip_prompt",
            client = self.client.display_name()
        )
        .into_owned()
        .into();
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt),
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

    fn render_parts(&self, plan: &ClientImportPlan, cx: &mut Context<Self>) -> ListSection {
        let tokens = theme_tokens(cx);
        let mut section = ListSection::segmented("client-import-parts-list");
        for part in plan.available_parts() {
            let weak = cx.weak_entity();
            let multiple = part == ClientImportPart::Profiles && plan.profiles.len() > 1;
            let label = if multiple {
                format!(
                    "{}  {}/{}",
                    part_label(part),
                    self.selected_profiles.len(),
                    plan.profiles.len()
                )
            } else {
                part_label(part)
            };
            let summary = if multiple {
                String::new()
            } else {
                part_summary(plan, part)
            };
            let checked = self.selected.contains(&part);
            let mut tile = SwitchTile::new(
                format!("client-import-part-{}", part_id(part)),
                label,
                checked,
            )
            .disabled(self.applying)
            .colors(editorial_list_item_colors(&tokens))
            .on_change(move |on, _, cx| {
                let _ = weak.update(cx, |this, cx| this.set_part_selected(part, on, cx));
            });
            if !summary.is_empty() {
                tile = tile.supporting(summary);
            }
            section = section.item(tile);
            if multiple {
                let mut choices = div().w_full().flex().flex_wrap().gap(px(6.));
                for (index, profile) in plan.profiles.iter().enumerate() {
                    let view = cx.weak_entity();
                    choices = choices.child(
                        Chip::filter(
                            format!("client-import-profile-{index}"),
                            profile.name.clone(),
                        )
                        .tonal(true)
                        .selected(self.selected_profiles.contains(&index))
                        .on_change(move |selected, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.set_profile_selected(index, selected, cx)
                            });
                        }),
                    );
                }
                section = section.item(setting_content_item(
                    "client-import-profiles",
                    part_label(part),
                    choices,
                    &tokens,
                ));
            }
            if part == ClientImportPart::Profiles {
                for (index, composition) in plan.compositions.iter().enumerate() {
                    let weak = cx.weak_entity();
                    let label = rust_i18n::t!(
                        "settings.maintenance.client_import.note.composition.convert",
                        id = composition.id,
                        groups = composition.group_count,
                        rules = composition.rule_count
                    )
                    .into_owned();
                    section = section.item(
                        SwitchTile::new(
                            format!("import-composition-{index}"),
                            label,
                            composition.selected,
                        )
                        .disabled(
                            self.applying
                                || !plan.composition_available(index, &self.selected_profiles),
                        )
                        .colors(editorial_list_item_colors(&tokens))
                        .on_change(move |on, _, cx| {
                            let _ = weak.update(cx, |this, cx| this.set_composition(index, on, cx));
                        }),
                    );
                }
            }
        }
        section
    }

    fn render_report(
        &self,
        report: &ClientImportReport,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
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
                "client-import-open-backup",
                rust_i18n::t!("settings.maintenance.client_import.open_backup_btn").into_owned(),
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
                        "client-import-applied",
                        rust_i18n::t!(
                            "settings.maintenance.client_import.applied",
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
                        format!("client-import-failed-{idx}"),
                        rust_i18n::t!(
                            "settings.maintenance.client_import.failed",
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
                        "settings.maintenance.client_import.backup_at",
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
                rust_i18n::t!("settings.maintenance.client_import.report_title").into_owned(),
                Some(open_backup.into_any_element()),
                group,
            ));

        if !report.notes.is_empty() {
            col = col.child(render_notes(
                "client-import-report-notes",
                &report.notes,
                cx,
            ));
        }
        col
    }
}

impl Render for ClientImportSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let client_name = self.client.display_name();
        let dir_field = editorial_text_field(
            "client-import-dir",
            rust_i18n::t!(
                "settings.maintenance.client_import.dir_label",
                client = client_name
            )
            .into_owned(),
            &self.dir_input,
            &tokens,
        )
        .disabled(self.applying);

        let browse_view = cx.weak_entity();
        let browse_btn = Button::tonal(
            "client-import-browse",
            rust_i18n::t!("settings.maintenance.client_import.browse_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::FOLDER_OPEN))
        .disabled(self.applying)
        .on_activate(move |window, cx| {
            let _ = browse_view.update(cx, |this, cx| this.browse(window, cx));
        });

        let browse_zip_btn = self.client.accepts_zip_archive().then(|| {
            let zip_view = cx.weak_entity();
            Button::tonal(
                "client-import-browse-zip",
                rust_i18n::t!("settings.maintenance.client_import.browse_zip_btn").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::UPLOAD_FILE))
            .disabled(self.applying)
            .on_activate(move |window, cx| {
                let _ = zip_view.update(cx, |this, cx| this.browse_zip(window, cx));
            })
        });

        let scan_view = cx.weak_entity();
        let scan_busy = self.scanning;
        let scan_btn = Button::filled(
            "client-import-scan",
            rust_i18n::t!("settings.maintenance.client_import.scan_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::SEARCH))
        .loading(scan_busy)
        .disabled(self.applying)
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
                        .when_some(browse_zip_btn, |row, btn| row.child(btn))
                        .child(scan_btn),
                ),
            );

        let mut body = SheetBody::new().child(dir_group);

        if let Some(error) = self.error.clone() {
            body = body.child(
                tonal_banner("client-import-error", error, SemanticTone::Danger)
                    .icon(symbol_icon(Symbol::ERROR)),
            );
        }

        if let Some(plan) = &self.plan {
            if plan.available_parts().is_empty() {
                body = body.child(
                    EmptyCanvas::new(
                        rust_i18n::t!(
                            "settings.maintenance.client_import.nothing",
                            client = client_name
                        )
                        .into_owned(),
                    )
                    .icon(symbol_icon(Symbol::FOLDER_OPEN).size(px(28.0))),
                );
            } else {
                body = body.child(editorial_list_section(
                    rust_i18n::t!("settings.maintenance.client_import.parts_title").into_owned(),
                    Some(
                        TonalPill::new(format!(
                            "{}/{}",
                            self.selected.len(),
                            plan.available_parts().len()
                        ))
                        .tone(TonalPillTone::Primary)
                        .into_any_element(),
                    ),
                    self.render_parts(plan, cx),
                ));
            }
            if !self.selected_profiles.is_empty() && !plan.reviews.is_empty() {
                let weak = cx.weak_entity();
                body = body.child(
                    Chip::filter(
                        "client-import-routing",
                        rust_i18n::t!("settings.maintenance.client_import.routing.title")
                            .into_owned(),
                    )
                    .tonal(true)
                    .selected(self.show_routing)
                    .on_change(move |on, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.show_routing = on;
                            cx.notify();
                        });
                    }),
                );
                if self.show_routing {
                    let global = self.selected.contains(&ClientImportPart::GlobalOverrides);
                    for &index in &self.selected_profiles {
                        if let Some(review) = plan.routing_review(index, global) {
                            body = body.child(routing_group(&plan.profiles[index].name, review));
                        }
                    }
                }
            }
            if !self.selection_notes.is_empty() {
                body = body.child(render_notes(
                    "client-import-plan-notes",
                    &self.selection_notes,
                    cx,
                ));
            }
        }

        if let Some(report) = &self.report {
            body = body.child(self.render_report(report, cx));
        }

        let apply_view = cx.weak_entity();
        let apply_busy = self.applying;
        let apply_btn = Button::filled(
            "client-import-apply",
            rust_i18n::t!("settings.maintenance.client_import.apply_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::MOVE_TO_INBOX))
        .loading(apply_busy)
        .disabled(self.plan.is_none() || self.selected.is_empty())
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| this.apply(window, cx));
        });

        div()
            .id("settings-client-import-sheet")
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
                            .id("client-import-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(body),
                    )
                    .child(Scrollbar::vertical("client-import-scrollbar", &self.scroll)),
            )
            .child(SheetFooter::new().child(apply_btn))
    }
}

fn routing_group(name: &str, review: verve_core::RoutingReview) -> impl IntoElement {
    use TonalPillTone as Tone;
    use verve_core::RoutingReview;
    let label = |key: &str| {
        rust_i18n::t!(format!("settings.maintenance.client_import.routing.{key}")).into_owned()
    };
    let mut badges = div().flex().flex_wrap().gap(px(6.));
    let mut rows = Vec::new();
    match review {
        RoutingReview::Missing => {
            badges = badges.child(TonalPill::new(label("missing")).tone(Tone::Warning))
        }
        RoutingReview::Failed => {
            badges = badges.child(TonalPill::new(label("failed")).tone(Tone::Error))
        }
        RoutingReview::Ready {
            nodes,
            groups,
            members,
            rules,
            reordered,
            skipped,
            scripts,
        } => {
            for (key, active) in [("skipped", skipped), ("scripts", scripts)] {
                if active {
                    badges = badges.child(TonalPill::new(label(key)).tone(Tone::Warning));
                }
            }
            for (key, counts) in [
                ("nodes", nodes),
                ("groups", groups),
                ("members", members),
                ("rules", rules),
            ] {
                let mut line = div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().child(Text::body_medium(label(key))));
                if counts.changed && counts.before == counts.after {
                    let state = if key == "rules" && reordered {
                        "order"
                    } else {
                        "changed"
                    };
                    line = line.child(TonalPill::new(label(state)).tone(Tone::Primary));
                }
                let value = if counts.before == counts.after {
                    counts.after.to_string()
                } else {
                    format!("{} → {}", counts.before, counts.after)
                };
                rows.push(
                    SegmentedRow::new()
                        .padding_x(px(14.))
                        .padding_y(px(8.))
                        .child(line.child(Text::body_medium(value).emphasized(counts.changed))),
                );
            }
        }
    }
    let header = div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Text::title_small(name.to_owned()).wrap()),
        )
        .child(badges);
    SegmentedGroup::new()
        .row(
            SegmentedRow::new()
                .padding_x(px(14.))
                .padding_y(px(10.))
                .child(header),
        )
        .rows(rows)
}

fn composition_rows(
    profile: Option<i64>,
    references: &[FlClashReference],
) -> impl Iterator<Item = (String, String, TonalPillTone)> + '_ {
    use FlClashReference as R;
    use FlClashSource as S;
    use TonalPillTone as Tone;
    let key = |name: &str| format!("settings.maintenance.client_import.note.composition.{name}");
    let label = move |name: &str| rust_i18n::t!(key(name)).into_owned();
    let mut title = label("title");
    if let Some(id) = profile {
        title.push_str(&format!(" {id}"));
    }
    std::iter::once((title, label("skipped"), Tone::Neutral)).chain(references.iter().map(
        move |reference| {
            let group_name = |id: i64| rust_i18n::t!(key("group"), group = id).into_owned();
            match *reference {
                R::Entry {
                    group,
                    position,
                    source,
                } => {
                    let (id, status, tone) = match source {
                        S::Standalone(id) => (Some(id), "standalone", Tone::Success),
                        S::NeedsRefresh(id) => (Some(id), "refresh", Tone::Warning),
                        S::Excluded(id) => (Some(id), "excluded", Tone::Neutral),
                        S::Ambiguous => (None, "ambiguous", Tone::Warning),
                        S::Missing => (None, "missing", Tone::Error),
                    };
                    let mut text = format!(
                        "{} · {}",
                        group_name(group),
                        rust_i18n::t!(key("position"), position = position)
                    );
                    if let Some(id) = id {
                        text.push_str(&format!(" → {}", rust_i18n::t!(key("source"), source = id)));
                    }
                    (text, label(status), tone)
                }
                R::UnreadableGroup(id) => (group_name(id), label("unreadable"), Tone::Error),
                R::UnreadableMetadata => (label("metadata"), label("unreadable"), Tone::Error),
                R::Empty => (label("empty"), String::new(), Tone::Neutral),
                R::Truncated => (label("truncated"), String::new(), Tone::Neutral),
            }
        },
    ))
}

fn render_notes(
    id: &'static str,
    notes: &[ClientImportNote],
    _cx: &mut Context<ClientImportSheet>,
) -> impl IntoElement {
    let mut groups = Vec::new();
    let mut ordinary: Option<SegmentedGroup> = None;
    for note in notes {
        if let ClientImportNote::FlClashCompositionSkipped {
            profile,
            references,
        } = note
        {
            if let Some(previous) = ordinary.take() {
                groups.push(previous);
            }
            let mut group = SegmentedGroup::new();
            for (index, (label, status, tone)) in composition_rows(*profile, references).enumerate()
            {
                let mut line = div().w_full().flex().items_center().gap(px(8.0)).child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .child(Text::body_medium(label).emphasized(index == 0).wrap()),
                );
                if !status.is_empty() {
                    line = line.child(div().flex_none().child(TonalPill::new(status).tone(tone)));
                }
                group = group.row(SegmentedRow::new().padding_y(px(10.0)).child(line));
            }
            groups.push(group);
        } else {
            let group = ordinary.take().unwrap_or_default();
            ordinary = Some(
                group.row(
                    SegmentedRow::new().padding_y(px(10.0)).child(
                        Text::body_small(note_text(note))
                            .color(ColorRole::OnSurface)
                            .wrap(),
                    ),
                ),
            );
        }
    }
    groups.extend(ordinary);
    div()
        .id(id)
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div().px(px(4.0)).child(
                EditorialHeader::new(
                    rust_i18n::t!("settings.maintenance.client_import.notes_title").into_owned(),
                )
                .section(),
            ),
        )
        .children(groups)
}

fn part_id(part: ClientImportPart) -> &'static str {
    match part {
        ClientImportPart::Profiles => "profiles",
        ClientImportPart::GlobalOverrides => "global-overrides",
        ClientImportPart::Dns => "dns",
        ClientImportPart::Network => "network",
        ClientImportPart::Preferences => "preferences",
    }
}

/// Localized name of an import part.
pub fn part_label(part: ClientImportPart) -> String {
    let key = match part {
        ClientImportPart::Profiles => "settings.maintenance.client_import.part.profiles",
        ClientImportPart::GlobalOverrides => {
            "settings.maintenance.client_import.part.global_overrides"
        }
        ClientImportPart::Dns => "settings.maintenance.client_import.part.dns",
        ClientImportPart::Network => "settings.maintenance.client_import.part.network",
        ClientImportPart::Preferences => "settings.maintenance.client_import.part.preferences",
    };
    rust_i18n::t!(key).into_owned()
}

/// One-line localized summary of what a part would import.
pub fn part_summary(plan: &ClientImportPlan, part: ClientImportPart) -> String {
    match part {
        ClientImportPart::Profiles => {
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
                "settings.maintenance.client_import.summary.profiles",
                remote = remote,
                local = plan.profiles.len() - remote,
                names = names.as_str()
            )
            .into_owned()
        }
        ClientImportPart::GlobalOverrides => {
            let mut items = Vec::new();
            if plan.global_merge.is_some() {
                items.push(
                    rust_i18n::t!("settings.maintenance.client_import.summary.global_merge")
                        .into_owned(),
                );
            }
            if plan.global_script.is_some() {
                items.push(
                    rust_i18n::t!("settings.maintenance.client_import.summary.global_script")
                        .into_owned(),
                );
            }
            items.join(" + ")
        }
        ClientImportPart::Dns => {
            let enabled = plan.dns.as_ref().is_some_and(|dns| dns.enabled);
            if enabled {
                rust_i18n::t!("settings.maintenance.client_import.summary.dns_on").into_owned()
            } else {
                rust_i18n::t!("settings.maintenance.client_import.summary.dns_off").into_owned()
            }
        }
        ClientImportPart::Network => plan.network.as_ref().map_or_else(String::new, |net| {
            rust_i18n::t!(
                "settings.maintenance.client_import.summary.network",
                port = net.mixed_port,
                stack = net.tun.stack.as_str(),
                bypass = net.system_proxy_bypass.len()
            )
            .into_owned()
        }),
        ClientImportPart::Preferences => {
            let Some(prefs) = plan.preferences.as_ref() else {
                return String::new();
            };
            let mut items = Vec::new();
            if prefs.theme_mode.is_some() || prefs.theme_seed_color.is_some() {
                items.push(
                    rust_i18n::t!("settings.maintenance.client_import.summary.theme").into_owned(),
                );
            }
            if prefs.locale.is_some() {
                items.push(
                    rust_i18n::t!("settings.maintenance.client_import.summary.language")
                        .into_owned(),
                );
            }
            if prefs.hotkeys.is_some() {
                items.push(
                    rust_i18n::t!("settings.maintenance.client_import.summary.hotkeys")
                        .into_owned(),
                );
            }
            if prefs.kernel.is_some() {
                items.push(
                    rust_i18n::t!("settings.maintenance.client_import.summary.kernel").into_owned(),
                );
            }
            items.join(" · ")
        }
    }
}

/// Localized text of an import note.
pub fn note_text(note: &ClientImportNote) -> String {
    let key = |k: &str| format!("settings.maintenance.client_import.note.{k}");
    match note {
        ClientImportNote::UnreadableFile { file, error } => {
            rust_i18n::t!(
                key("unreadable"),
                file = file.as_str(),
                error = error.as_str()
            )
        }
        ClientImportNote::Unparsable { file, error } => {
            rust_i18n::t!(
                key("unparsable"),
                file = file.as_str(),
                error = error.as_str()
            )
        }
        ClientImportNote::LocalProfileSkipped { name } => {
            rust_i18n::t!(key("local_skipped"), name = name.as_str())
        }
        ClientImportNote::RemoteProfileNeedsRefresh { name } => {
            rust_i18n::t!(key("needs_refresh"), name = name.as_str())
        }
        ClientImportNote::ProfileAlreadyPresent { name } => {
            rust_i18n::t!(key("already_present"), name = name.as_str())
        }
        ClientImportNote::SequencesConverted { name } => {
            rust_i18n::t!(key("sequences_converted"), name = name.as_str())
        }
        ClientImportNote::PortKept { port, kept } => {
            rust_i18n::t!(key("port_kept"), port = port, kept = kept)
        }
        ClientImportNote::SwitchesSkipped => rust_i18n::t!(key("switches_skipped")),
        ClientImportNote::UnknownLanguage(language) => {
            rust_i18n::t!(key("unknown_language"), language = language.as_str())
        }
        ClientImportNote::UnmappedHotkey(entry) => {
            rust_i18n::t!(key("unmapped_hotkey"), entry = entry.as_str())
        }
        ClientImportNote::SettingsIgnored(keys) => {
            rust_i18n::t!(key("settings_ignored"), keys = keys.join(", ").as_str())
        }
        ClientImportNote::ActivateFailed(error) => {
            rust_i18n::t!(key("activate_failed"), error = error.as_str())
        }
        ClientImportNote::IncompatibleScript { name, reason } => {
            rust_i18n::t!(
                key("incompatible_script"),
                name = name.as_str(),
                reason = reason.as_str()
            )
        }
        ClientImportNote::OverridesCombined { target, count } => {
            rust_i18n::t!(
                key("overrides_combined"),
                target = target.as_str(),
                count = count
            )
        }
        ClientImportNote::FlClashCompositionSkipped {
            profile,
            references,
        } => {
            return composition_rows(*profile, references)
                .map(|(text, status, _)| {
                    if status.is_empty() {
                        text
                    } else {
                        format!("{text} · {status}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
        }
        ClientImportNote::PartialMapping { detail } => {
            rust_i18n::t!(key("partial_mapping"), detail = detail.as_str())
        }
        ClientImportNote::AcceptInvalidCertsEnabled { name } => {
            rust_i18n::t!(key("accept_invalid_certs"), name = name.as_str())
        }
    }
    .into_owned()
}

impl SettingsView {
    /// Opens the scoped `520px` [`ClientImportSheet`] for `client`.
    ///
    /// Automatically kicks off an initial scan when `client`'s default data directory is detected
    /// on disk.
    pub fn open_client_import_sheet(
        &self,
        client: ImportClient,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ClientImportSheet> {
        let commands = self.commands.clone();
        let sheet = cx.new(|cx| ClientImportSheet::new(client, commands, window, cx));
        if client.detect_default_dir().is_some() {
            sheet.update(cx, |this, cx| this.scan(window, cx));
        }
        let spec = SideSheetSpec::new(
            rust_i18n::t!(
                "settings.maintenance.client_import.title",
                client = client.display_name()
            )
            .into_owned(),
            sheet.clone().into(),
        )
        .width(px(520.0));
        self.shell.open_sheet(spec, window, cx);
        sheet
    }

    pub(super) fn render_client_import_item(
        &self,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> ListItem {
        let view = cx.weak_entity();
        let outer_density = material_theme(cx).layout.density;
        let choose_client_label =
            rust_i18n::t!("settings.maintenance.client_import.choose_client_btn").into_owned();
        let trigger = ThemeScope::new(
            Button::tonal(
                "settings-client-import-trigger",
                choose_client_label.clone(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::MOVE_TO_INBOX))
            .trailing_icon(symbol_icon(Symbol::ARROW_DROP_DOWN)),
        )
        .density(outer_density);

        // `gpui_material::Menu` caps its scroll viewport at `min(viewport_h * 0.7, 420px)`.
        // Rendering the 9-client list under `Density::Compact` (44px rows + 12px editorial
        // surface padding = 408px) keeps all 9 items visible without scrolling on standard
        // desktop windows, while still scrolling cleanly (with unclipped rounded corners and
        // shadows in `gpui-material 0.6.0+`) on very short viewports.
        let item_style = MenuItemStyle {
            shape: Some(CornerRole::Medium.shape()),
            ..Default::default()
        };
        let menu = ThemeScope::new(
            Menu::new_with(
                "settings-client-import-menu",
                trigger,
                move |_window, _cx| {
                    let detected_label: SharedString =
                        rust_i18n::t!("settings.maintenance.client_import.detected_badge")
                            .into_owned()
                            .into();
                    ImportClient::ALL
                        .into_iter()
                        .map(|client| {
                            let view = view.clone();
                            let detected = client.detect_default_dir().is_some();
                            let item = MenuItem::new(
                                format!("settings-client-import-{}", client.id()),
                                client.display_name(),
                            )
                            .appearance(item_style)
                            .on_activate(move |window, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    let _ = this.open_client_import_sheet(client, window, cx);
                                });
                            });
                            if detected {
                                let badge_label = detected_label.clone();
                                item.trailing(move || {
                                    div().flex_none().child(
                                        TonalPill::new(badge_label.clone())
                                            .tone(TonalPillTone::Primary),
                                    )
                                })
                            } else {
                                item
                            }
                        })
                        .collect::<Vec<_>>()
                },
            )
            .accessible_label(choose_client_label)
            .anchor(Anchor::TopRight)
            .appearance(editorial_menu_style()),
        )
        .density(Density::Compact);

        setting_action_item(
            "settings-client-import-row",
            rust_i18n::t!("settings.import_from_client").into_owned(),
            None,
            menu,
            tokens,
        )
    }
}
