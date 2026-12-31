//! Windows AppContainer inventory and per-app loopback permissions.
use super::SettingsView;
use crate::bridge::CommandDispatcher;
use crate::shell::{ConfirmDialogSpec, ShellHandle, SideSheetSpec};
use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use gpui_material::{Button, ControlSize, Scrollbar, TextField, TextFieldEvent, TextFieldState};
use rust_i18n::t;
use verve_core::uwp::{Container, Report, Route};
use verve_ui_kit::{ModeButtonGroup, ModeOption, TonalPill, TonalPillTone, theme_tokens};

const PAGE: usize = 8;

struct UwpSheet {
    commands: CommandDispatcher,
    shell: ShellHandle,
    query: Entity<TextFieldState>,
    _watch: Subscription,
    scroll: ScrollHandle,
    report: Option<Report>,
    busy: bool,
    notice: Option<(String, TonalPillTone)>,
    only_exempt: bool,
    page: usize,
}

impl SettingsView {
    /// Open a fresh read-only inventory. Mutations require a second confirmation.
    pub fn open_uwp(&self, window: &mut Window, cx: &mut Context<Self>) {
        let sheet = cx.new(|cx: &mut Context<UwpSheet>| {
            let query = cx.new(|cx| TextFieldState::new(window, cx));
            let watch = cx.subscribe(&query, |this, _, event: &TextFieldEvent, cx| {
                if matches!(event, TextFieldEvent::Change) {
                    this.go(0, cx);
                }
            });
            let mut sheet = UwpSheet {
                commands: self.commands.clone(),
                shell: self.shell.clone(),
                query,
                _watch: watch,
                scroll: ScrollHandle::new(),
                report: None,
                busy: false,
                notice: None,
                only_exempt: false,
                page: 0,
            };
            sheet.request(None, cx);
            sheet
        });
        self.shell.open_sheet(
            SideSheetSpec::new(t!("settings.network.uwp.title").into_owned(), sheet.into())
                .width(px(650.)),
            window,
            cx,
        );
    }
}

impl UwpSheet {
    fn request(&mut self, change: Option<Container>, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.notice = None;
        cx.notify();
        let bus = self.commands.bus().clone();
        let name = change.as_ref().map(|a| a.name.clone());
        cx.spawn(async move |weak, cx| {
            let result = bus.uwp_diagnostics(change).await;
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(report) => {
                        this.report = Some(report);
                        this.notice = name.map(|app| {
                            (
                                t!("settings.network.uwp.verified", app = app).into_owned(),
                                TonalPillTone::Success,
                            )
                        });
                    }
                    Err(_) => {
                        this.report = None;
                        let message = if name.is_some() {
                            t!("settings.network.uwp.failed")
                        } else {
                            t!("settings.network.uwp.error")
                        };
                        this.notice = Some((message.into_owned(), TonalPillTone::Error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm(&self, app: Container, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let (title, desc) = if app.allowed {
            (
                t!("settings.network.uwp.revoke_title", app = &app.name),
                t!("settings.network.uwp.revoke_desc", family = &app.family),
            )
        } else {
            (
                t!("settings.network.uwp.grant_title", app = &app.name),
                t!("settings.network.uwp.grant_desc", family = &app.family),
            )
        };
        let spec = ConfirmDialogSpec::new(
            title.into_owned(),
            desc.into_owned(),
            action_label(&app),
            move |_, cx| {
                let _ = weak.update(cx, |this, cx| this.request(Some(app.clone()), cx));
            },
        );
        self.shell.open_confirm(spec, window, cx);
    }

    fn go(&mut self, page: usize, cx: &mut Context<Self>) {
        self.page = page;
        self.scroll = ScrollHandle::new();
        cx.notify();
    }

    fn results(&self, report: &Report, cx: &Context<Self>) -> gpui::Div {
        let tokens = theme_tokens(cx);
        let query = self.query.read(cx).value().trim().to_lowercase();
        let apps = report
            .apps
            .iter()
            .filter(|app| {
                (!self.only_exempt || app.allowed)
                    && (query.is_empty()
                        || app.name.to_lowercase().contains(&query)
                        || app.family.to_lowercase().contains(&query)
                        || app.sid().contains(&query))
            })
            .collect::<Vec<_>>();
        let last = apps.len().saturating_sub(1) / PAGE;
        let page = self.page.min(last);
        let weak = cx.weak_entity();
        let filter = ModeButtonGroup::new(
            "uwp-filter",
            t!("settings.network.uwp.title").into_owned(),
            [
                ModeOption::new("all", t!("settings.network.uwp.all").into_owned()),
                ModeOption::new("exempt", t!("settings.network.uwp.only").into_owned()),
            ],
        )
        .selected(if self.only_exempt { "exempt" } else { "all" })
        .size(ControlSize::Small)
        .on_change(move |selected, _, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.only_exempt = selected.as_ref() == "exempt";
                this.go(0, cx);
            });
        });
        let mut bar = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(filter)
            .child(div().flex_1());
        if last > 0 {
            let arrow = |id: &'static str, title: &'static str, index: usize| {
                let weak = cx.weak_entity();
                Button::text(id, title)
                    .size(ControlSize::Small)
                    .disabled(index == page)
                    .on_activate(move |_, cx| {
                        let _ = weak.update(cx, |this, cx| this.go(index, cx));
                    })
            };
            bar = bar
                .child(arrow("uwp-prev", "‹", page.saturating_sub(1)))
                .child(format!("{} / {}", page + 1, last + 1))
                .child(arrow("uwp-next", "›", (page + 1).min(last)));
        }
        let mut body = div().w_full();
        if apps.is_empty() {
            body = body.child(t!("settings.network.uwp.empty").into_owned());
        }
        for app in apps.into_iter().skip(page * PAGE).take(PAGE) {
            let weak = cx.weak_entity();
            let selected = app.clone();
            let badge = if app.allowed {
                TonalPill::new(t!("settings.network.uwp.allowed").into_owned())
                    .tone(TonalPillTone::Success)
            } else {
                TonalPill::new(t!("settings.network.uwp.blocked").into_owned())
            };
            let action = Button::text(
                SharedString::from(format!("uwp-change-{}", app.sid())),
                action_label(app),
            )
            .size(ControlSize::Small)
            .disabled(self.busy || !report.route.can_change(app.allowed))
            .on_activate(move |window, cx| {
                let _ = weak.update(cx, |this, cx| this.confirm(selected.clone(), window, cx));
            });
            let mut identity = div()
                .flex_1()
                .min_w_0()
                .child(div().truncate().child(app.name.clone()));
            if report
                .apps
                .iter()
                .any(|other| other.name == app.name && other.sid() != app.sid())
            {
                identity = identity.child(div().text_sm().truncate().child(app.family.clone()));
            }
            body = body.child(
                div()
                    .mb(px(4.))
                    .px(px(12.))
                    .py(px(9.))
                    .rounded(px(14.))
                    .bg(tokens.surface_container_low)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(identity)
                    .child(badge)
                    .child(action),
            );
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("uwp-list")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(body),
                    )
                    .child(Scrollbar::vertical("uwp-scroll", &self.scroll)),
            )
    }
}

fn action_label(app: &Container) -> String {
    if app.allowed {
        t!("settings.network.uwp.revoke")
    } else {
        t!("settings.network.uwp.grant")
    }
    .into_owned()
}

impl Render for UwpSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let mut root = div().size_full().flex().flex_col().gap(px(12.)).child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div().flex_1().min_w_0().child(
                        TextField::filled(
                            "uwp-search",
                            t!("settings.network.uwp.search").into_owned(),
                            &self.query,
                        )
                        .clearable(true),
                    ),
                )
                .child(
                    Button::tonal(
                        "uwp-refresh",
                        t!("settings.network.uwp.refresh").into_owned(),
                    )
                    .loading(self.busy)
                    .on_activate(move |_, cx| {
                        let _ = weak.update(cx, |this, cx| this.request(None, cx));
                    }),
                ),
        );
        if let Some((text, tone)) = &self.notice {
            root = root.child(TonalPill::new(text.clone()).tone(*tone));
        }
        if let Some(report) = &self.report {
            let (label, tone) = match report.route {
                Route::Local(port) => (
                    t!("settings.network.uwp.local", port = port),
                    TonalPillTone::Success,
                ),
                Route::Unavailable(port) => (
                    t!("settings.network.uwp.offline", port = port),
                    TonalPillTone::Error,
                ),
                Route::Automatic => (t!("settings.network.uwp.auto"), TonalPillTone::Info),
                Route::Other => (t!("settings.network.uwp.other"), TonalPillTone::Warning),
                Route::Off => (t!("settings.network.uwp.off"), TonalPillTone::Info),
            };
            let mut status = div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .child(TonalPill::new(label.into_owned()).tone(tone));
            if report.tun {
                status = status.child(
                    TonalPill::new(t!("settings.network.uwp.tun").into_owned())
                        .tone(TonalPillTone::Info),
                );
            }
            root = root.child(status).child(self.results(report, cx));
        }
        root
    }
}
