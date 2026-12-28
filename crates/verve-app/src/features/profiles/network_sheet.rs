//! Device-local network binding picker.
use super::{CommandDispatcher, ProfilesView, ShellHandle, SideSheetSpec, symbol_icon};
use gpui::{
    AppContext, Context, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_material::{Button, ButtonVariant, IconButton, Text};
use gpui_material_symbols::Symbol;
use rust_i18n::t;
use verve_core::{CoreError, NetworkBindingReview, sys::NetworkInterfaceKind};
use verve_ui_kit::{SheetBody, SheetFooter};

struct NetworkSheet {
    shell: ShellHandle,
    commands: CommandDispatcher,
    options: Vec<(Option<String>, String)>,
    review: Option<NetworkBindingReview>,
    selection: Option<String>,
    busy: bool,
}

impl ProfilesView {
    /// Open the current device's network binding.
    pub fn open_network_binding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut options = vec![(None, t!("profiles.binding.none").into_owned())];
        options.extend(
            self.store
                .read(cx)
                .profiles()
                .profiles
                .iter()
                .map(|p| (Some(p.id.clone()), p.name.clone())),
        );
        let sheet = cx.new(|_| NetworkSheet {
            shell: self.shell.clone(),
            commands: self.commands.clone(),
            options,
            review: None,
            selection: None,
            busy: false,
        });
        sheet.update(cx, |sheet, cx| sheet.request(None, window, cx));
        self.shell.open_sheet(
            SideSheetSpec::new(t!("profiles.binding.title").into_owned(), sheet.into())
                .width(px(432.)),
            window,
            cx,
        );
    }
}

impl NetworkSheet {
    fn request(
        &mut self,
        save: Option<NetworkBindingReview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        let commands = self.commands.clone();
        let selected = self.selection.clone();
        let weak = cx.weak_entity();
        cx.notify();
        window
            .spawn(cx, async move |cx| {
                let saving = save.is_some();
                let result = match save {
                    Some(review) => commands.bind_network(review, selected).await,
                    None => commands.review_network().await,
                };
                let _ = cx.update(|window, cx| {
                    weak.update(cx, |this, cx| {
                        this.busy = false;
                        match result {
                            Ok(_) if saving => this.shell.close_sheet(window, cx),
                            Ok(review) => {
                                this.selection = review.profile_id().map(str::to_owned);
                                this.review = Some(review);
                            }
                            Err(err) => {
                                commands.notify_core_error(&err);
                                if !saving || matches!(err, CoreError::PreviewExpired) {
                                    this.review = None;
                                    this.selection = None;
                                    if saving {
                                        this.request(None, window, cx);
                                    }
                                }
                            }
                        }
                        cx.notify();
                    })
                });
            })
            .detach();
    }
}
impl Render for NetworkSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let kind = self.review.as_ref().and_then(NetworkBindingReview::kind);
        let label = match kind {
            Some(NetworkInterfaceKind::Wifi) => "Wi-Fi".to_string(),
            Some(NetworkInterfaceKind::Ethernet) => t!("profiles.binding.ethernet").into_owned(),
            Some(NetworkInterfaceKind::Other) => t!("profiles.binding.current").into_owned(),
            None if self.busy => t!("profiles.binding.reading").into_owned(),
            None => t!("profiles.binding.unavailable").into_owned(),
        };
        let refresh = cx.weak_entity();
        let mut body = SheetBody::new().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(Text::title_medium(label))
                .child(
                    IconButton::new(
                        "network-refresh",
                        t!("common.refresh").into_owned(),
                        symbol_icon(Symbol::REFRESH),
                    )
                    .disabled(self.busy)
                    .on_activate(move |window, cx| {
                        let _ = refresh.update(cx, |this, cx| this.request(None, window, cx));
                    }),
                ),
        );
        if kind.is_some() {
            let mut choices = div().flex().flex_wrap().gap(px(8.));
            for (i, (id, name)) in self.options.iter().enumerate() {
                let weak = cx.weak_entity();
                let id = id.clone();
                let mut choice = Button::new(format!("network-option-{i}"), name.clone());
                if self.selection == id {
                    choice = choice
                        .variant(ButtonVariant::Filled)
                        .leading_icon(symbol_icon(Symbol::CHECK));
                } else {
                    choice = choice.variant(ButtonVariant::FilledTonal);
                }
                choices = choices.child(choice.disabled(self.busy).on_activate(move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.selection = id.clone();
                        cx.notify();
                    });
                }));
            }
            body = body.child(choices);
        }
        let submit = cx.weak_entity();
        let changed = self
            .review
            .as_ref()
            .is_some_and(|r| r.profile_id() != self.selection.as_deref());
        let footer = SheetFooter::new().child(
            Button::tonal("network-save", t!("common.save").into_owned())
                .disabled(self.busy || kind.is_none() || !changed)
                .loading(self.busy)
                .on_activate(move |window, cx| {
                    let _ =
                        submit.update(cx, |this, cx| this.request(this.review.clone(), window, cx));
                }),
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("network-options")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(footer)
    }
}
