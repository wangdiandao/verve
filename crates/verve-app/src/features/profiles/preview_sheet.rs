//! One remote update per sheet. Closing the sheet drops the unapplied candidate.

use super::{
    CommandDispatcher, DETAIL_SHEET_WIDTH_PX, ProfilesView, ShellHandle, SideSheetSpec, symbol_icon,
};
use gpui::{
    AppContext, Context, InteractiveElement, IntoElement, ParentElement, Render, Styled, Window,
    div, px,
};
use gpui_material::{Button, ButtonVariant, ControlSize, Text, theme::ColorRole};
use gpui_material_symbols::Symbol;
use verve_core::{NamedChanges, SubscriptionPreview};
use verve_ui_kit::{SegmentedGroup, SegmentedRow, SheetBody, SheetFooter};

struct PreviewSheet {
    shell: ShellHandle,
    commands: CommandDispatcher,
    preview: Option<SubscriptionPreview>,
    applying: bool,
    name: String,
}

impl ProfilesView {
    /// Opens a scoped update preview for a remote profile.
    pub fn preview_update(
        &mut self,
        id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_profile_refreshing_in_slice(&id, self.store.read(cx).profiles()) {
            return;
        }
        let title = rust_i18n::t!("profiles.preview.title", name = name).into_owned();
        let commands = self.commands.clone();
        let sheet = cx.new(|_| PreviewSheet {
            shell: self.shell.clone(),
            commands: commands.clone(),
            preview: None,
            applying: false,
            name,
        });
        let weak = sheet.downgrade();
        self.shell.open_sheet(
            SideSheetSpec::new(title, sheet.into()).width(px(DETAIL_SHEET_WIDTH_PX)),
            window,
            cx,
        );
        window
            .spawn(cx, async move |cx| {
                let result = commands.preview_update(id).await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        match result {
                            Ok(preview) if !preview.not_modified => {
                                this.preview = Some(preview);
                                cx.notify();
                                return;
                            }
                            Ok(_) => commands
                                .notify_info(rust_i18n::t!("profiles.preview.latest").into_owned()),
                            Err(err) => commands.notify_core_error(&err),
                        }
                        this.shell.close_sheet(window, cx);
                    });
                });
            })
            .detach();
    }
}

fn row(label: String, value: String) -> SegmentedRow {
    SegmentedRow::new()
        .padding_x(px(16.))
        .padding_y(px(14.))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(Text::title_small(label))
                .child(Text::body_medium(value).color(ColorRole::Primary)),
        )
}

fn named_rows(mut group: SegmentedGroup, label: String, delta: &NamedChanges) -> SegmentedGroup {
    let mut content = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(Text::title_small(label));
    let mut visible = false;
    for (sign, names, total) in [
        ("+".to_owned(), &delta.added_names, delta.added),
        ("−".to_owned(), &delta.removed_names, delta.removed),
        (
            rust_i18n::t!("profiles.preview.changed").into_owned(),
            &delta.modified_names,
            delta.modified,
        ),
    ] {
        if !names.is_empty() {
            visible = true;
            let more = if total > names.len() { " …" } else { "" };
            content = content.child(
                div()
                    .w_full()
                    .flex()
                    .gap(px(12.))
                    .child(div().flex_none().child(
                        Text::title_small(format!("{sign} {total}")).color(ColorRole::Primary),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Text::body_medium(format!("{}{more}", names.join(" · ")))),
                    ),
            );
        }
    }
    if visible {
        group = group.row(
            SegmentedRow::new()
                .padding_x(px(16.))
                .padding_y(px(14.))
                .child(content),
        );
    }
    group
}

impl PreviewSheet {
    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.preview.take() else {
            return;
        };
        self.applying = true;
        cx.notify();
        let weak = cx.weak_entity();
        let name = self.name.clone();
        let commands = self.commands.clone();
        window
            .spawn(cx, async move |cx| {
                let result = commands.apply_update_preview(preview).await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| this.shell.close_sheet(window, cx));
                    match result {
                        Ok(()) => commands.notify_info(
                            rust_i18n::t!("profiles.preview.updated", name = name).into_owned(),
                        ),
                        Err(err) => commands.notify_core_error(&err),
                    }
                });
            })
            .detach();
    }
}

impl Render for PreviewSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = SheetBody::new();
        if let Some(preview) = &self.preview {
            let diff = &preview.changes;
            let mut group = SegmentedGroup::new();
            if !diff.runtime_changed {
                group = group.row(
                    SegmentedRow::new()
                        .padding_x(px(16.))
                        .padding_y(px(14.))
                        .child(Text::title_small(
                            rust_i18n::t!("profiles.preview.same").into_owned(),
                        )),
                );
            }
            if !diff.affected.is_empty() {
                group = group.row(
                    SegmentedRow::new()
                        .padding_x(px(16.))
                        .padding_y(px(14.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(
                                    Text::title_small(
                                        rust_i18n::t!("profiles.preview.affected").into_owned(),
                                    )
                                    .color(ColorRole::Error),
                                )
                                .child(Text::body_medium(diff.affected.join("\n"))),
                        ),
                );
            }
            if diff.pending_inbounds {
                group = group.row(row(
                    rust_i18n::t!("profiles.inbounds.scope").into_owned(),
                    rust_i18n::t!("profiles.inbounds.pending").into_owned(),
                ));
            }
            group = named_rows(
                group,
                rust_i18n::t!("profiles.preview.nodes").into_owned(),
                &diff.proxies,
            );
            group = named_rows(
                group,
                rust_i18n::t!("profiles.preview.groups").into_owned(),
                &diff.groups,
            );
            let changed = rust_i18n::t!("profiles.preview.changed").into_owned();
            if let Some((a, b)) = diff.rules {
                group = group.row(row(
                    rust_i18n::t!("profiles.preview.rules").into_owned(),
                    if a == b {
                        changed.clone()
                    } else {
                        format!("{a} → {b}")
                    },
                ));
            }
            if diff.dns {
                group = group.row(row("DNS".into(), changed.clone()));
            }
            if diff.other {
                group = group.row(row(
                    rust_i18n::t!("profiles.preview.other").into_owned(),
                    changed,
                ));
            }
            if diff.skipped > 0 {
                group = group.row(row(
                    rust_i18n::t!("profiles.preview.skipped").into_owned(),
                    diff.skipped.to_string(),
                ));
            }
            body = body.child(group);
        } else if !self.applying {
            return div()
                .id("subscription-preview-loading")
                .w_full()
                .flex()
                .justify_center()
                .py(px(32.))
                .child(
                    verve_ui_kit::MorphLoader::new(
                        "update-preview-loader",
                        rust_i18n::t!("profiles.preview.action").into_owned(),
                    )
                    .size(px(36.)),
                );
        }
        let shell = self.shell.clone();
        let weak = cx.weak_entity();
        let footer = SheetFooter::new()
            .child(
                Button::new(
                    "preview-cancel",
                    rust_i18n::t!("common.cancel").into_owned(),
                )
                .variant(ButtonVariant::Text)
                .size(ControlSize::Small)
                .disabled(self.applying)
                .on_activate(move |window, cx| {
                    shell.request_close_sheet(window, cx);
                }),
            )
            .child(
                Button::new("preview-apply", rust_i18n::t!("common.apply").into_owned())
                    .variant(ButtonVariant::Filled)
                    .size(ControlSize::Small)
                    .leading_icon(symbol_icon(Symbol::CHECK))
                    .loading(self.applying)
                    .on_activate(move |window, cx| {
                        let _ = weak.update(cx, |this, cx| this.apply(window, cx));
                    }),
            );
        div()
            .id("subscription-preview")
            .w_full()
            .child(body.child(footer))
    }
}
