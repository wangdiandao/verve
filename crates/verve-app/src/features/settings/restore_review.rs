//! Both encrypted restore sources use one scoped confirmation surface.

use crate::bridge::CommandDispatcher;
use crate::shell::{ModalDialogSpec, ShellHandle};
use gpui::{
    App, AppContext, Context, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_material::{Button, ButtonVariant, ControlSize, SemanticTone, Text};
use verve_core::{RestorePreview, RestoreSource};
use verve_ui_kit::{MorphLoader, SegmentedGroup, SegmentedRow, SheetFooter, theme_tokens};

type Success = Box<dyn FnOnce(&mut Window, &mut App)>;

struct Review {
    commands: CommandDispatcher,
    shell: ShellHandle,
    preview: Option<RestorePreview>,
    success: Option<Success>,
}

pub(super) fn open(
    shell: &ShellHandle,
    commands: CommandDispatcher,
    source: RestoreSource,
    passphrase: Option<String>,
    on_success: impl FnOnce(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|_| Review {
        commands: commands.clone(),
        shell: shell.clone(),
        preview: None,
        success: Some(Box::new(on_success)),
    });
    let weak = view.downgrade();
    shell.open_modal(
        ModalDialogSpec::new(
            rust_i18n::t!("settings.maintenance.review.title").into_owned(),
            view.into(),
        ),
        window,
        cx,
    );
    window
        .spawn(cx, async move |cx| {
            let result = commands.preview_backup_restore(source, passphrase).await;
            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |this, cx| match result {
                    Ok(preview) => {
                        this.preview = Some(preview);
                        cx.notify();
                    }
                    Err(err) => {
                        this.shell.close_modal(window, cx);
                        this.commands.notify_core_error(&err);
                    }
                });
            });
        })
        .detach();
}

impl Review {
    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.preview.take() else {
            return;
        };
        let Some(success) = self.success.take() else {
            return;
        };
        cx.notify();
        let weak = cx.weak_entity();
        let commands = self.commands.clone();
        window
            .spawn(cx, async move |cx| {
                let result = commands.apply_backup_restore(preview).await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| this.shell.close_modal(window, cx));
                    match result {
                        Ok(()) => success(window, cx),
                        Err(err) => commands.notify_core_error(&err),
                    }
                });
            })
            .detach();
    }
}

fn row(label: String, value: String) -> SegmentedRow {
    SegmentedRow::new()
        .padding_x(px(16.))
        .padding_y(px(12.))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.))
                .child(Text::title_small(label))
                .child(Text::body_medium(value)),
        )
}

impl Render for Review {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let applying = self.success.is_none();
        let tokens = theme_tokens(cx);
        let mut body = div()
            .id("restore-preview-card")
            .w(px(440.))
            .max_w_full()
            .p(px(24.))
            .rounded(px(28.))
            .bg(tokens.surface_container_high)
            .text_color(tokens.on_surface)
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(Text::title_large(
                rust_i18n::t!("settings.maintenance.review.title").into_owned(),
            ));
        if let Some(preview) = &self.preview {
            let changes = preview.changes();
            let mut group = SegmentedGroup::new().row(row(
                rust_i18n::t!("settings.maintenance.review.active").into_owned(),
                changes
                    .active
                    .clone()
                    .unwrap_or_else(|| rust_i18n::t!("common.none").into_owned()),
            ));
            for (label, names) in [
                (
                    rust_i18n::t!("settings.maintenance.review.added"),
                    &changes.added,
                ),
                (
                    rust_i18n::t!("settings.maintenance.review.replaced"),
                    &changes.replaced,
                ),
                (
                    rust_i18n::t!("settings.maintenance.review.removed"),
                    &changes.removed,
                ),
            ] {
                if !names.is_empty() {
                    group = group.row(
                        SegmentedRow::new()
                            .padding_x(px(16.))
                            .padding_y(px(12.))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.))
                                    .child(Text::title_small(format!("{label}  {}", names.len())))
                                    .child(Text::body_medium(names.join(" · "))),
                            ),
                    );
                }
            }
            if changes.overrides > 0 {
                group = group.row(row(
                    rust_i18n::t!("settings.maintenance.review.overrides").into_owned(),
                    changes.overrides.to_string(),
                ));
            }
            if changes.orphaned > 0 {
                group = group.row(row(
                    rust_i18n::t!("settings.maintenance.review.orphaned").into_owned(),
                    changes.orphaned.to_string(),
                ));
            }
            let status = if changes.settings_changed {
                rust_i18n::t!("settings.maintenance.review.changed")
            } else {
                rust_i18n::t!("settings.maintenance.review.unchanged")
            };
            group = group
                .row(row(
                    rust_i18n::t!("settings.maintenance.review.settings").into_owned(),
                    status.into_owned(),
                ))
                .row(
                    SegmentedRow::new()
                        .padding_x(px(16.))
                        .padding_y(px(12.))
                        .child(Text::title_small(
                            rust_i18n::t!("settings.maintenance.review.kept").into_owned(),
                        )),
                );
            body = body.child(
                div()
                    .id("restore-preview-list")
                    .w_full()
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .child(group),
            );
        } else {
            let label = if applying {
                rust_i18n::t!("settings.maintenance.review.applying")
            } else {
                rust_i18n::t!("settings.maintenance.review.checking")
            };
            body = body.child(div().flex().justify_center().py(px(32.)).child(
                MorphLoader::new("restore-preview-loading", label.into_owned()).size(px(36.)),
            ));
        }
        let weak = cx.weak_entity();
        let shell = self.shell.clone();
        let footer = SheetFooter::new()
            .child(
                Button::new(
                    "restore-preview-cancel",
                    rust_i18n::t!("common.cancel").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::Text)
                .disabled(applying)
                .on_activate(move |window, cx| shell.close_modal(window, cx)),
            )
            .child(
                Button::filled(
                    "restore-preview-confirm",
                    rust_i18n::t!("settings.maintenance.local_backup.restore_confirm_btn")
                        .into_owned(),
                )
                .size(ControlSize::Small)
                .tone(SemanticTone::Danger)
                .disabled(self.preview.is_none())
                .on_activate(move |window, cx| {
                    let _ = weak.update(cx, |this, cx| this.apply(window, cx));
                }),
            );
        body.child(footer)
    }
}
