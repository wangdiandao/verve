//! Build Sub-Store download requests locally. The subscription importer owns all network I/O.
use super::ProfilesView;
use crate::shell::SideSheetSpec;
use gpui::{
    AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, Subscription,
    WeakEntity, Window, div, px,
};
use gpui_material::{Button, ControlSize, Text, TextField, TextFieldState};
use rust_i18n::t;
use url::Url;
use verve_ui_kit::{ModeButtonGroup, ModeOption, SheetBody};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Single,
    Collection,
    Link,
}

struct Download {
    address: String,
    origin: String,
}

fn download(kind: Kind, base: &str, name: &str) -> Option<Download> {
    let raw = base.trim();
    if raw.contains('\\')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        || raw.split_once("://")?.1.starts_with(['/', '?', '#'])
    {
        return None;
    }
    let mut url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() || url.fragment().is_some() {
        return None;
    }
    let origin = url.origin().ascii_serialization();
    if kind == Kind::Link {
        return Some(Download {
            address: raw.to_owned(),
            origin,
        });
    }
    let name = name.trim();
    if matches!(name, "" | "." | "..")
        || name.chars().any(char::is_control)
        || url
            .query_pairs()
            .any(|(key, _)| matches!(key.as_ref(), "target" | "platform"))
        || url.path().contains("/download/")
    {
        return None;
    }
    {
        let mut segments = url.path_segments_mut().ok()?;
        segments.pop_if_empty().push("download");
        if kind == Kind::Collection {
            segments.push("collection");
        }
        segments.push(name);
    }
    url.query_pairs_mut().append_pair("target", "ClashMeta");
    Some(Download {
        address: url.into(),
        origin,
    })
}

struct Sheet {
    owner: WeakEntity<ProfilesView>,
    kind: Kind,
    backend: Entity<TextFieldState>,
    link: Entity<TextFieldState>,
    name: Entity<TextFieldState>,
    _subscriptions: Vec<Subscription>,
}

impl ProfilesView {
    pub(super) fn substore_button(&self, cx: &Context<Self>) -> Button {
        let owner = cx.weak_entity();
        Button::text("profiles-substore", "Sub-Store")
            .size(ControlSize::Small)
            .disabled(self.importing_url || self.scanning_qr)
            .on_activate(move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    let view = cx.new(|cx: &mut Context<Sheet>| {
                        let backend = cx.new(|cx| TextFieldState::new(window, cx).masked(true));
                        let link = cx.new(|cx| TextFieldState::new(window, cx).masked(true));
                        let name = cx.new(|cx| TextFieldState::new(window, cx));
                        let subscriptions = [&backend, &link, &name]
                            .into_iter()
                            .map(|field| cx.observe(field, |_, _, cx| cx.notify()))
                            .collect();
                        Sheet {
                            owner: owner.clone(),
                            kind: Kind::Single,
                            backend,
                            link,
                            name,
                            _subscriptions: subscriptions,
                        }
                    });
                    this.shell.open_sheet(
                        SideSheetSpec::new("Sub-Store", view.into()).width(px(530.)),
                        window,
                        cx,
                    );
                });
            })
    }
}

impl Render for Sheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let mode = ModeButtonGroup::new(
            "substore-mode",
            "Sub-Store",
            [
                ModeOption::new("single", t!("profiles.substore.single").into_owned()),
                ModeOption::new(
                    "collection",
                    t!("profiles.substore.collection").into_owned(),
                ),
                ModeOption::new("link", t!("profiles.substore.link").into_owned()),
            ],
        )
        .selected(match self.kind {
            Kind::Single => "single",
            Kind::Collection => "collection",
            Kind::Link => "link",
        })
        .size(ControlSize::Small)
        .on_change(move |kind, _, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.kind = match kind.as_ref() {
                    "link" => Kind::Link,
                    "collection" => Kind::Collection,
                    _ => Kind::Single,
                };
                cx.notify();
            });
        });
        let (address, label) = if self.kind == Kind::Link {
            (&self.link, t!("profiles.substore.link"))
        } else {
            (&self.backend, t!("profiles.substore.backend"))
        };
        let mut body = SheetBody::new().child(mode).child(TextField::secure(
            "substore-address",
            label.into_owned(),
            address,
        ));
        if self.kind != Kind::Link {
            body = body.child(TextField::filled(
                "substore-name",
                t!("profiles.substore.name").into_owned(),
                &self.name,
            ));
        }
        let base = address.read(cx).value();
        let name = self.name.read(cx).value();
        let candidate = download(self.kind, &base, &name);
        if let Some(item) = candidate.as_ref() {
            body = body.child(Text::body_medium(item.origin.clone()).wrap());
        } else if !base.is_empty() && (self.kind == Kind::Link || !name.is_empty()) {
            body = body.child(
                Text::body_medium(t!("profiles.substore.invalid").into_owned())
                    .color(gpui_material::theme::ColorRole::Error),
            );
        }
        let owner = self.owner.clone();
        body.child(
            div().w_full().flex().justify_end().child(
                Button::filled("substore-import", t!("common.import").into_owned())
                    .disabled(candidate.is_none())
                    .on_activate(move |window, cx| {
                        if let Some(item) = &candidate {
                            let _ = owner.update(cx, |view, cx| {
                                if view.submit_subscription(&item.address, false, window, cx) {
                                    view.shell.close_sheet(window, cx);
                                }
                            });
                        }
                    }),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escaped_names_do_not_change_origin_or_prefix() {
        let item = download(
            Kind::Collection,
            "https://user:key@example.org:9443/a%20b/?token=x%2By",
            "A/B ?#",
        )
        .unwrap();
        assert_eq!(item.origin, "https://example.org:9443");
        assert_eq!(
            item.address,
            "https://user:key@example.org:9443/a%20b/download/collection/A%2FB%20%3F%23?token=x%2By&target=ClashMeta"
        );
        assert_eq!(
            super::super::redact_subscription_url(&item.address),
            "https://example.org:9443/***"
        );
        assert_eq!(
            download(Kind::Single, "http://localhost:3000", "香港")
                .unwrap()
                .address,
            "http://localhost:3000/download/%E9%A6%99%E6%B8%AF?target=ClashMeta"
        );
    }

    #[test]
    fn existing_links_are_preserved_and_invalid_inputs_rejected() {
        let link = "https://example.org/key/download/demo?token=abc&target=Mihomo";
        assert_eq!(download(Kind::Link, link, "").unwrap().address, link);
        assert!(download(Kind::Single, link, "name").is_none());
        for base in [
            "file:///x",
            "https:///host",
            "http://foo/#key",
            "https://a b.com",
            "http://foo/?target=other",
        ] {
            assert!(download(Kind::Collection, base, "name").is_none());
        }
        for name in ["", "  ", "..", ".", "a\nb"] {
            assert!(download(Kind::Single, "https://example.org", name).is_none());
        }
    }
}
