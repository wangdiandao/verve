//! Explicit browser handoff. The remote page receives no controller credentials.
use crate::features::settings::{
    SettingsView,
    validators::{format_list_entries, parse_list_entries},
};
use crate::{
    bridge::{CommandDispatcher, UiStore},
    shell::{ConfirmDialogSpec, ShellHandle, SideSheetSpec, os_open},
};
use gpui::{
    AppContext, ClipboardItem, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    Render, ScrollHandle, StatefulInteractiveElement, Styled, Subscription, WeakEntity, Window,
    div, px,
};
use gpui_material::{Button, ControlSize, Scrollbar, Text, TextField, TextFieldState};
use rust_i18n::t;
use std::net::{IpAddr, SocketAddr};
use url::{Host, Url};
use verve_ui_kit::{SheetBody, TonalPill, TonalPillTone};

fn panel_url(input: &str) -> Option<Url> {
    let raw = input.trim();
    let (_, rest) = raw.split_once("://")?;
    if raw.len() > 2048
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        || rest.starts_with('/')
        || rest.split('/').next()?.contains('@')
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    let local = match url.host()? {
        Host::Domain(name) => name == "localhost",
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    };
    if !(url.scheme() == "https" || url.scheme() == "http" && local)
        || url.port() == Some(0)
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host_str()?.contains(['*', ','])
    {
        return None;
    }
    Some(url)
}

fn endpoint(addr: &str) -> Option<String> {
    let mut addr = addr.parse::<SocketAddr>().ok()?;
    if addr.ip().is_unspecified() {
        addr.set_ip(match addr.ip() {
            IpAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
            IpAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
        });
    }
    Some(format!("http://{addr}"))
}

impl SettingsView {
    pub(super) fn panel_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let weak = cx.weak_entity();
        Button::tonal(
            "controller-panel",
            t!("settings.panel.connect").into_owned(),
        )
        .size(ControlSize::Small)
        .on_activate(move |window, cx| {
            let _ = weak.update(cx, |this, cx| this.open_remote_panel(window, cx));
        })
    }

    /// Open connection details without editing the controller configuration.
    pub fn open_remote_panel(&self, window: &mut Window, cx: &mut Context<Self>) {
        let this = self;
        let owner = cx.weak_entity();
        let sheet = cx.new(|cx: &mut Context<Panel>| {
            let input = cx.new(|cx| TextFieldState::new(window, cx).placeholder("https://"));
            let watch = cx.observe(&input, |_, _, cx| cx.notify());
            let store = this.store.clone();
            let updates = cx.observe(&store, |_, _, cx| cx.notify());
            Panel {
                owner,
                store,
                input,
                shell: this.shell.clone(),
                commands: this.commands.clone(),
                scroll: ScrollHandle::new(),
                _watch: [watch, updates],
            }
        });
        this.shell.open_sheet(
            SideSheetSpec::new(t!("settings.panel.title").into_owned(), sheet.into())
                .width(px(520.)),
            window,
            cx,
        );
    }

    fn stage_origin(&mut self, origin: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.kernel.ext_ctrl_saving {
            return;
        }
        let Some(inputs) = &self.kernel.inputs else {
            return;
        };
        let field = &inputs.ext_ctrl_cors_origins;
        let mut origins = parse_list_entries(field.read(cx).value().as_ref());
        if !origins.contains(&origin) && !origins.iter().any(|s| s == "*") {
            origins.push(origin);
            field.update(cx, |state, cx| {
                state.set_value(format_list_entries(&origins), window, cx)
            });
            self.kernel.dirty.ext_ctrl_cors_origins = true;
            self.kernel.ext_ctrl_error = None;
            self.commands
                .notify_info(t!("settings.panel.added").into_owned());
        }
        self.shell.close_sheet(window, cx);
        cx.notify();
    }
}

struct Panel {
    owner: WeakEntity<SettingsView>,
    store: Entity<UiStore>,
    input: Entity<TextFieldState>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    scroll: ScrollHandle,
    _watch: [Subscription; 2],
}

impl Panel {
    fn confirm_secret(&self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        self.shell.open_confirm(
            ConfirmDialogSpec::new(
                t!("settings.panel.confirm").into_owned(),
                t!("settings.panel.risk").into_owned(),
                t!("settings.panel.secret").into_owned(),
                move |_, cx| {
                    let _ = weak.update(cx, |panel, cx| {
                        let cfg = &panel.store.read(cx).settings().syncable.external_controller;
                        if cfg.enabled && !cfg.secret.is_empty() {
                            cx.write_to_clipboard(ClipboardItem::new_string(cfg.secret.clone()));
                            panel
                                .commands
                                .notify_info(t!("settings.panel.copied").into_owned());
                        }
                    });
                },
            ),
            window,
            cx,
        );
    }
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let raw = self.input.read(cx).value().to_string();
        let url = panel_url(&raw);
        let origin = url.as_ref().map(|u| u.origin().ascii_serialization());
        let cfg = &self.store.read(cx).settings().syncable.external_controller;
        let wildcard = cfg.cors_allow_origins.iter().any(|s| s == "*");
        let allowed = wildcard
            || origin
                .as_ref()
                .is_some_and(|s| cfg.cors_allow_origins.contains(s));
        let mut body = SheetBody::new().child(
            TextField::filled(
                "panel-url",
                t!("settings.panel.address").into_owned(),
                &self.input,
            )
            .clearable(true),
        );
        for (i, saved) in cfg.cors_allow_origins.iter().enumerate() {
            if panel_url(saved).is_some_and(|u| u.origin().ascii_serialization() == *saved) {
                let field = self.input.clone();
                let saved = saved.clone();
                body = body.child(
                    Button::text(("panel-origin", i), saved.clone())
                        .size(ControlSize::Small)
                        .on_activate(move |window, cx| {
                            field.update(cx, |s, cx| s.set_value(saved.clone(), window, cx))
                        }),
                );
            }
        }
        if url.is_none() && !raw.trim().is_empty() {
            body = body.child(
                Text::body_medium(t!("settings.panel.invalid").into_owned())
                    .color(gpui_material::theme::ColorRole::Error),
            );
        }
        if let Some(value) = &origin {
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(Text::body_medium(value.clone()));
            if allowed {
                let label = if wildcard {
                    t!("settings.panel.wildcard")
                } else {
                    t!("settings.panel.allowed")
                };
                row = row.child(TonalPill::new(label.into_owned()).tone(if wildcard {
                    TonalPillTone::Warning
                } else {
                    TonalPillTone::Success
                }));
            }
            body = body.child(row);
        }
        let owner = self.owner.clone();
        let commands = self.commands.clone();
        let mut actions = div().flex().flex_wrap().gap(px(8.));
        if !allowed {
            actions = actions.child(
                Button::tonal("panel-stage", t!("settings.panel.add").into_owned())
                    .disabled(origin.is_none())
                    .on_activate(move |window, cx| {
                        if let Some(origin) = &origin {
                            let _ = owner.update(cx, |view, cx| {
                                view.stage_origin(origin.clone(), window, cx)
                            });
                        }
                    }),
            );
        }
        body = body.child(
            actions.child(
                Button::filled("panel-open", t!("settings.panel.open").into_owned())
                    .disabled(!cfg.enabled || !allowed || url.is_none())
                    .on_activate(move |_, cx| {
                        let Some(url) = url.clone() else { return };
                        // ShellExecute may pump window messages. Keep it off GPUI's dispatch stack.
                        let task = commands
                            .tokio_handle()
                            .spawn_blocking(move || os_open::open_url(url.as_str()));
                        let commands = commands.clone();
                        cx.spawn(async move |_| match task.await {
                            Ok(Ok(())) => (),
                            Ok(Err(error)) => commands.notify_error(error),
                            Err(_) => {
                                commands.notify_error(t!("settings.panel.failed").into_owned())
                            }
                        })
                        .detach();
                    }),
            ),
        );
        if let Some(address) = endpoint(&cfg.listen_addr).filter(|_| cfg.enabled) {
            let commands = self.commands.clone();
            let weak = cx.weak_entity();
            body = body
                .child(Text::title_small(t!("settings.panel.saved").into_owned()))
                .child(Text::body_medium(address.clone()))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.))
                        .child(
                            Button::tonal("panel-copy", t!("settings.panel.copy").into_owned())
                                .on_activate(move |_, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        address.clone(),
                                    ));
                                    commands.notify_info(t!("settings.panel.copied").into_owned());
                                }),
                        )
                        .child(
                            Button::tonal("panel-secret", t!("settings.panel.secret").into_owned())
                                .disabled(cfg.secret.is_empty())
                                .on_activate(move |window, cx| {
                                    let _ =
                                        weak.update(cx, |this, cx| this.confirm_secret(window, cx));
                                }),
                        ),
                );
        } else {
            body = body.child(
                TonalPill::new(t!("settings.panel.pending").into_owned())
                    .tone(TonalPillTone::Neutral),
            );
        }
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("panel-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(body),
            )
            .child(Scrollbar::vertical("panel-scrollbar", &self.scroll))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_origin_and_private_credentials() {
        let panel = panel_url("https://EXAMPLE.org:8443/ui/").unwrap();
        assert_eq!(
            panel.origin().ascii_serialization(),
            "https://example.org:8443"
        );
        assert_eq!(panel.path(), "/ui/");
        for safe in [
            "http://localhost:8080",
            "http://[::1]",
            "http://127.0.0.1:9090/ui/",
        ] {
            assert!(panel_url(safe).is_some());
        }
        for invalid in [
            "https://*",
            "https://*.example.org",
            "http://example.org",
            "javascript:alert(1)",
            "https://foo@host",
            "https://host/?secret=x",
            "https://host/#token",
            "https://a,b",
            "http://localhost.example.org",
            "https://foo\\bar",
        ] {
            assert!(panel_url(invalid).is_none(), "{invalid}");
        }
        assert_eq!(endpoint("0.0.0.0:9090").unwrap(), "http://127.0.0.1:9090");
        assert_eq!(endpoint("[::]:9090").unwrap(), "http://[::1]:9090");
    }
}
