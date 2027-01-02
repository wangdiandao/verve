//! Local archive schedule within the encrypted backup sheet.
use super::LocalBackupSheet;
use crate::bridge::CommandDispatcher;
use crate::features::settings::{editorial_secure_field, validation_error_pill};
use crate::shell::nav::symbol_icon;
use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, Subscription,
    WeakEntity, Window, div, px,
};
use gpui_material::{Button, ButtonVariant, ControlSize, IconButton, Text, TextFieldState};
use gpui_material_symbols::Symbol;
use rust_i18n::t;
use verve_core::{LocalBackupAction as Action, LocalBackupFailure, LocalBackupStatus};
use verve_ui_kit::{SheetBody, SheetFooter, format_unix_datetime, theme_tokens};

pub(super) struct Panel {
    parent: WeakEntity<LocalBackupSheet>,
    commands: CommandDispatcher,
    pass: Entity<TextFieldState>,
    minutes: u32,
    status: Option<LocalBackupStatus>,
    busy: bool,
    _input: Subscription,
}

impl Panel {
    pub(super) fn new(
        parent: WeakEntity<LocalBackupSheet>,
        commands: CommandDispatcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pass = cx.new(|cx| TextFieldState::new(window, cx).masked(true));
        let input = cx.observe(&pass, |_, _, cx| cx.notify());
        let mut panel = Self {
            parent,
            commands,
            pass,
            minutes: 1440,
            status: None,
            busy: false,
            _input: input,
        };
        panel.request(Action::Status, window, cx);
        panel
    }
    fn request(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        let submitted = matches!(action, Action::Enable { .. } | Action::Disable);
        cx.notify();
        window
            .spawn(cx, async move |cx| {
                let result = commands.local_backup(action).await;
                let success = result.is_ok();
                let status = match result {
                    Ok(status) => Some(status),
                    Err(err) => {
                        commands.notify_core_error(&err);
                        commands.local_backup(Action::Status).await.ok()
                    }
                };
                let _ = cx.update(|window, cx| {
                    weak.update(cx, |this, cx| {
                        this.busy = false;
                        if success && submitted {
                            this.pass
                                .update(cx, |p, cx| p.set_value(String::new(), window, cx));
                        }
                        if (this.status.is_none() || success && submitted)
                            && let Some(minutes) = status.as_ref().and_then(|s| s.minutes)
                        {
                            this.minutes = minutes;
                        }
                        this.status = status;
                        cx.notify();
                    })
                });
            })
            .detach();
    }
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let status = self.status.clone().unwrap_or_default();
        let enabled = status.minutes.is_some();
        let locked = self.busy || status.running || self.status.is_none();
        let refresh = cx.weak_entity();
        let mut body = SheetBody::new().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(Text::title_medium(
                    if status.running {
                        t!("settings.maintenance.schedule.running")
                    } else {
                        t!("settings.maintenance.schedule.frequency")
                    }
                    .into_owned(),
                ))
                .child(
                    IconButton::new(
                        "schedule-refresh",
                        t!("common.refresh").into_owned(),
                        symbol_icon(Symbol::REFRESH),
                    )
                    .disabled(self.busy)
                    .on_activate(move |window, cx| {
                        let _ =
                            refresh.update(cx, |this, cx| this.request(Action::Status, window, cx));
                    }),
                ),
        );
        let mut intervals = div().flex().flex_wrap().gap(px(6.));
        for (minutes, label) in [
            (60, t!("settings.maintenance.schedule.hour")),
            (360, t!("settings.maintenance.schedule.six")),
            (1440, t!("settings.maintenance.schedule.day")),
            (10080, t!("settings.maintenance.schedule.week")),
        ] {
            let weak = cx.weak_entity();
            intervals = intervals.child(
                Button::new(format!("local-schedule-{minutes}"), label.into_owned())
                    .size(ControlSize::Small)
                    .variant(if self.minutes == minutes {
                        ButtonVariant::Filled
                    } else {
                        ButtonVariant::FilledTonal
                    })
                    .disabled(locked)
                    .on_activate(move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.minutes = minutes;
                            cx.notify();
                        });
                    }),
            );
        }
        let pass_label = if enabled {
            t!("settings.maintenance.schedule.saved")
        } else {
            t!("settings.maintenance.local_backup.passphrase_label")
        };
        body = body.child(intervals).child(editorial_secure_field(
            "schedule-pass",
            pass_label.into_owned(),
            &self.pass,
            &tokens,
        ));
        if let Some(failure) = status.failure {
            let message = match failure {
                LocalBackupFailure::Credential => t!("settings.maintenance.schedule.credential"),
                LocalBackupFailure::Archive => t!("settings.maintenance.schedule.archive"),
                LocalBackupFailure::Storage => t!("settings.maintenance.schedule.storage"),
            };
            body = body.child(validation_error_pill(message.into_owned()));
        }
        if let (Some(created), Some(path)) = (status.created_at, status.path) {
            let parent = self.parent.clone();
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(Text::label_large(
                                t!("settings.maintenance.schedule.last").into_owned(),
                            ))
                            .child(Text::body_medium(format_unix_datetime(created as i64))),
                    )
                    .child(
                        Button::tonal(
                            "schedule-restore",
                            t!("settings.maintenance.schedule.restore").into_owned(),
                        )
                        .size(ControlSize::Small)
                        .disabled(locked)
                        .on_activate(move |window, cx| {
                            let _ = parent.update(cx, |sheet, cx| {
                                sheet.settings_view.update(cx, |view, cx| {
                                    view.set_local_backup_drafts(
                                        "",
                                        path.to_string_lossy().into_owned(),
                                        window,
                                        cx,
                                    )
                                });
                                sheet.switch(false, window, cx);
                            });
                        }),
                    ),
            );
        }
        if let Some(due) = status.next_check {
            body = body.child(
                div()
                    .flex()
                    .justify_between()
                    .child(Text::label_large(
                        t!("settings.maintenance.schedule.next").into_owned(),
                    ))
                    .child(Text::body_medium(format_unix_datetime(due))),
            );
        }
        let mut footer = SheetFooter::new();
        if enabled {
            let disable = cx.weak_entity();
            footer = footer.child(
                Button::new(
                    "schedule-disable",
                    t!("settings.maintenance.schedule.disable").into_owned(),
                )
                .variant(ButtonVariant::Text)
                .disabled(locked)
                .on_activate(move |window, cx| {
                    let _ =
                        disable.update(cx, |this, cx| this.request(Action::Disable, window, cx));
                }),
            );
        }
        let has_secret = !self.pass.read(cx).value().is_empty();
        let update = status.minutes != Some(self.minutes) || has_secret;
        let label = if !enabled {
            t!("settings.maintenance.schedule.enable")
        } else if update {
            t!("settings.maintenance.schedule.update")
        } else if status.failure.is_some() {
            t!("settings.maintenance.schedule.retry")
        } else {
            t!("settings.maintenance.schedule.now")
        };
        let submit = cx.weak_entity();
        footer = footer.child(
            Button::filled("schedule-submit", label.into_owned())
                .disabled(locked || !enabled && !has_secret)
                .loading(self.busy)
                .on_activate(move |window, cx| {
                    let _ = submit.update(cx, |this, cx| {
                        let action = if update {
                            let secret = this.pass.read(cx).value().to_string();
                            Action::Enable {
                                minutes: this.minutes,
                                passphrase: (!secret.is_empty()).then_some(secret),
                            }
                        } else {
                            Action::Run
                        };
                        this.request(action, window, cx);
                    });
                }),
        );
        div().flex().flex_col().child(body).child(footer)
    }
}
