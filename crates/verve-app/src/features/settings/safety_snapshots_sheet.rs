//! Scoped 480px Local Safety Snapshots side sheet listing automatic `pre-restore-*` and
//! `import-*` safety snapshots with refresh and guarded one-click restore.

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use gpui_material::theme::ColorRole;
use gpui_material::{Button, ButtonVariant, ControlSize, Scrollbar, SemanticTone, Text};
use gpui_material_symbols::Symbol;
use verve_core::sync::{LocalSafetySnapshot, LocalSafetySnapshotKind};
use verve_ui_kit::{
    EmptyCanvas, MorphLoader, SegmentedGroup, SegmentedRow, TonalPill, TonalPillTone,
    format_unix_datetime,
};

use super::tonal_banner;
use crate::bridge::CommandDispatcher;
use crate::shell::nav::symbol_icon;
use crate::shell::{ConfirmDialogSpec, ShellHandle};

/// Scoped side sheet displaying automatic local safety snapshots (`pre-restore-*` and `import-*`)
/// with guarded Restore controls.
pub struct LocalSafetySnapshotsSheet {
    commands: CommandDispatcher,
    shell: ShellHandle,
    snapshots: Vec<LocalSafetySnapshot>,
    loading: bool,
    busy_snapshot_id: Option<String>,
    error_message: Option<String>,
    scroll: ScrollHandle,
}

impl LocalSafetySnapshotsSheet {
    /// Creates a [`LocalSafetySnapshotsSheet`] and loads local safety snapshots immediately.
    pub fn new(
        commands: CommandDispatcher,
        shell: ShellHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut sheet = Self {
            commands,
            shell,
            snapshots: Vec::new(),
            loading: true,
            busy_snapshot_id: None,
            error_message: None,
            scroll: ScrollHandle::new(),
        };
        sheet.refresh(window, cx);
        sheet
    }

    /// Returns the currently loaded local safety snapshots.
    pub fn snapshots(&self) -> &[LocalSafetySnapshot] {
        &self.snapshots
    }

    /// Reloads the managed safety snapshot list from `backups/`.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        self.error_message = None;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_list_local_safety_snapshots().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.loading = false;
                        match res {
                            Ok(list) => {
                                this.snapshots = list;
                                this.error_message = None;
                            }
                            Err(err) => {
                                this.error_message = Some(crate::i18n::localize_core_error(&err));
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    fn request_restore(&self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let restore_id = id.clone();
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!("settings.maintenance.safety_snapshots.restore_confirm_title")
                .into_owned(),
            rust_i18n::t!(
                "settings.maintenance.safety_snapshots.restore_confirm_desc",
                id = id.as_str()
            )
            .into_owned(),
            rust_i18n::t!("settings.maintenance.safety_snapshots.restore_confirm_btn").into_owned(),
            move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.execute_restore(restore_id.clone(), window, cx);
                });
            },
        )
        .destructive(true);
        self.shell.open_confirm(spec, window, cx);
    }

    fn execute_restore(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.busy_snapshot_id = Some(id.clone());
        self.error_message = None;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_restore_local_safety_snapshot(id.clone())
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.busy_snapshot_id = None;
                        match res {
                            Ok(()) => {
                                this.commands.notify_info(
                                    rust_i18n::t!(
                                        "settings.maintenance.safety_snapshots.restored_toast",
                                        id = id.as_str()
                                    )
                                    .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.error_message = Some(crate::i18n::localize_core_error(&err));
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }
}

impl Render for LocalSafetySnapshotsSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let refresh_view = cx.weak_entity();
        let refresh_btn = Button::tonal(
            "safety-snapshots-refresh",
            rust_i18n::t!("common.refresh").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::REFRESH))
        .loading(self.loading)
        .on_activate(move |window, cx| {
            let _ = refresh_view.update(cx, |this, cx| {
                this.refresh(window, cx);
            });
        });

        let header = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                TonalPill::new(
                    rust_i18n::t!(
                        "settings.maintenance.safety_snapshots.count",
                        count = self.snapshots.len()
                    )
                    .into_owned(),
                )
                .tone(TonalPillTone::Secondary),
            )
            .child(refresh_btn);

        let list_body = if self.loading && self.snapshots.is_empty() {
            div()
                .flex_1()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    MorphLoader::new(
                        "safety-snapshots-center-loader",
                        rust_i18n::t!("common.refresh").into_owned(),
                    )
                    .size(px(48.0))
                    .contained(true),
                )
                .into_any_element()
        } else if self.snapshots.is_empty() {
            EmptyCanvas::new(
                rust_i18n::t!("settings.maintenance.safety_snapshots.empty").into_owned(),
            )
            .icon(symbol_icon(Symbol::HISTORY).size(px(28.0)))
            .into_any_element()
        } else {
            let mut group = SegmentedGroup::new();

            for (idx, snap) in self.snapshots.iter().enumerate() {
                let is_busy = self.busy_snapshot_id.as_deref() == Some(snap.id.as_str());
                let kind_label = match snap.kind {
                    LocalSafetySnapshotKind::PreRestore => {
                        rust_i18n::t!("settings.maintenance.safety_snapshots.kind_pre_restore")
                            .into_owned()
                    }
                    LocalSafetySnapshotKind::Import => {
                        rust_i18n::t!("settings.maintenance.safety_snapshots.kind_import")
                            .into_owned()
                    }
                };
                let kind_tone = match snap.kind {
                    LocalSafetySnapshotKind::PreRestore => TonalPillTone::Warning,
                    LocalSafetySnapshotKind::Import => TonalPillTone::Secondary,
                };
                let created_str = if snap.created_at_unix_secs > 0 {
                    format_unix_datetime(snap.created_at_unix_secs as i64)
                } else {
                    rust_i18n::t!("common.none").into_owned()
                };
                let counts_str = rust_i18n::t!(
                    "settings.maintenance.safety_snapshots.item_counts",
                    profiles = snap.profile_count,
                    overrides = snap.override_count
                )
                .into_owned();

                let restore_view = cx.weak_entity();
                let restore_id = snap.id.clone();
                let restore_btn = Button::new(
                    format!("safety-snapshot-restore-{idx}"),
                    rust_i18n::t!("settings.maintenance.safety_snapshots.restore_btn").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::FilledTonal)
                .leading_icon(symbol_icon(Symbol::UNDO))
                .loading(is_busy)
                .on_activate(move |window, cx| {
                    let _ = restore_view.update(cx, |this, cx| {
                        this.request_restore(restore_id.clone(), window, cx);
                    });
                });

                let mut pills = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(TonalPill::new(kind_label).tone(kind_tone))
                    .child(TonalPill::new(created_str).tone(TonalPillTone::Neutral))
                    .child(TonalPill::new(counts_str).tone(TonalPillTone::Neutral));
                if let Some(ref source) = snap.source_tag {
                    pills =
                        pills.child(TonalPill::new(source.clone()).tone(TonalPillTone::Neutral));
                }

                group = group.row(
                    SegmentedRow::new().child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                Text::title_small(snap.id.clone())
                                    .emphasized(true)
                                    .color(ColorRole::OnSurface),
                            )
                            .child(pills)
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(restore_btn),
                            ),
                    ),
                );
            }

            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    div()
                        .id("safety-snapshots-list")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .child(group),
                )
                .child(Scrollbar::vertical(
                    "safety-snapshots-scrollbar",
                    &self.scroll,
                ))
                .into_any_element()
        };

        div()
            .id("settings-safety-snapshots-sheet")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(header)
            .when_some(self.error_message.clone(), |el, msg| {
                el.child(
                    tonal_banner("safety-snapshots-error", msg, SemanticTone::Danger)
                        .icon(symbol_icon(Symbol::ERROR)),
                )
            })
            .child(list_body)
    }
}
