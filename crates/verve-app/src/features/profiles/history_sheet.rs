//! Remote profile history uses local metadata. The selected YAML stays inside core.

use super::{
    CommandDispatcher, ConfirmDialogSpec, DETAIL_SHEET_WIDTH_PX, ProfilesView, ShellHandle,
    SideSheetSpec, symbol_icon,
};
use gpui::{AppContext, Context, IntoElement, ParentElement, Render, Styled, Window, div, px};
use gpui_material::{Button, ControlSize, Text};
use gpui_material_symbols::Symbol;
use verve_core::config::{ProfileSource, SubscriptionHistory};
use verve_ui_kit::{
    EmptyCanvas, MorphLoader, SegmentedGroup, SegmentedRow, SheetBody, TonalPill, TonalPillTone,
    format_bytes, format_unix_datetime,
};

struct HistorySheet {
    profile_id: String,
    shell: ShellHandle,
    commands: CommandDispatcher,
    history: Option<SubscriptionHistory>,
    restoring: Option<i64>,
}

impl ProfilesView {
    /// Open local history for an existing remote subscription.
    pub fn open_subscription_history(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(profile) = self
            .store
            .read(cx)
            .profiles()
            .profiles
            .iter()
            .find(|p| p.id == id && matches!(p.source, ProfileSource::Remote { .. }))
        else {
            return false;
        };
        let title =
            rust_i18n::t!("profiles.history.title", name = profile.name.as_str()).into_owned();
        let commands = self.commands.clone();
        let id = id.to_owned();
        let sheet = cx.new(|_| HistorySheet {
            profile_id: id.clone(),
            commands: commands.clone(),
            shell: self.shell.clone(),
            history: None,
            restoring: None,
        });
        let weak = sheet.downgrade();
        self.shell.open_sheet(
            SideSheetSpec::new(title, sheet.into()).width(px(DETAIL_SHEET_WIDTH_PX)),
            window,
            cx,
        );
        window
            .spawn(cx, async move |cx| {
                let result = commands.subscription_history(id).await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| match result {
                        Ok(history) => {
                            this.history = Some(history);
                            cx.notify();
                        }
                        Err(err) => {
                            commands.notify_core_error(&err);
                            this.shell.close_sheet(window, cx);
                        }
                    });
                });
            })
            .detach();
        true
    }
}

impl HistorySheet {
    fn confirm(&self, revision: i64, timestamp: &str, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!(
                "profiles.history.confirm",
                time = timestamp,
                revision = revision
            )
            .into_owned(),
            rust_i18n::t!("profiles.history.effect").into_owned(),
            rust_i18n::t!("profiles.history.restore").into_owned(),
            move |window, cx| {
                let _ = weak.update(cx, |this, cx| this.restore(revision, window, cx));
            },
        );
        self.shell.open_confirm(spec, window, cx);
    }

    fn restore(&mut self, revision: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.restoring.is_some() {
            return;
        }
        self.restoring = Some(revision);
        cx.notify();
        let commands = self.commands.clone();
        let id = self.profile_id.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = commands.restore_subscription_revision(id, revision).await;
                let _ = cx.update(|window, cx| match result {
                    Ok(()) => {
                        commands
                            .notify_info(rust_i18n::t!("profiles.history.restored").into_owned());
                        let _ = weak.update(cx, |this, cx| this.shell.close_sheet(window, cx));
                    }
                    Err(err) => {
                        commands.notify_core_error(&err);
                        let _ = weak.update(cx, |this, cx| {
                            this.restoring = None;
                            cx.notify();
                        });
                    }
                });
            })
            .detach();
    }
}

impl Render for HistorySheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(history) = &self.history else {
            return SheetBody::new().child(
                MorphLoader::new(
                    "history-load",
                    rust_i18n::t!("profiles.history.action").into_owned(),
                )
                .size(px(32.)),
            );
        };
        let mut body = SheetBody::new();
        if history.paused {
            body = body.child(
                TonalPill::new(rust_i18n::t!("profiles.history.paused").into_owned())
                    .tone(TonalPillTone::Warning),
            );
        }
        if history.revisions.is_empty() {
            return body.child(
                EmptyCanvas::new(rust_i18n::t!("profiles.history.empty").into_owned())
                    .icon(symbol_icon(Symbol::HISTORY)),
            );
        }
        let mut group = SegmentedGroup::new();
        for saved in &history.revisions {
            let revision = saved.id;
            let timestamp = format_unix_datetime(saved.archived_at);
            let weak = cx.weak_entity();
            group = group.row(
                SegmentedRow::new()
                    .padding_x(px(16.))
                    .padding_y(px(12.))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.))
                                    .child(Text::title_small(timestamp.clone()))
                                    .child(Text::body_medium(format!(
                                        "#{revision} · {}",
                                        format_bytes(saved.bytes)
                                    ))),
                            )
                            .child(
                                Button::tonal(
                                    format!("profile-restore-{revision}"),
                                    rust_i18n::t!("profiles.history.restore").into_owned(),
                                )
                                .size(ControlSize::Small)
                                .leading_icon(symbol_icon(Symbol::HISTORY))
                                .loading(self.restoring == Some(revision))
                                .disabled(self.restoring.is_some())
                                .on_activate(move |window, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.confirm(revision, &timestamp, window, cx)
                                    });
                                }),
                            ),
                    ),
            );
        }
        body.child(group)
    }
}
