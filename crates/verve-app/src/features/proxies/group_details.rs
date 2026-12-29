//! Live group inspector with an explicit, single-target test.

mod chain;
mod probe;
use chain::Kind;
use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use gpui_material::{Scrollbar, Text};
use verve_core::kernel::{ProxyDelayState, ProxyGroup};
use verve_core::{DomainKind, ProxiesSlice, delay_probe_origin};
use verve_ui_kit::{SegmentedGroup, SegmentedRow, SheetBody, format_unix_datetime};

use super::ProxiesView;
use super::model::{
    is_delay_stale, is_group_clickable, is_group_fixed, is_group_pinnable, localized_group_kind,
    resolve_delay_test_url, resolve_group_leaf,
};
use crate::bridge::{DomainChanged, UiStore};
use crate::features::profile_metrics::current_unix_secs;
use crate::shell::SideSheetSpec;

struct GroupDetails {
    store: Entity<UiStore>,
    name: String,
    commands: crate::bridge::CommandDispatcher,
    probe: Option<Entity<probe::Panel>>,
    scroll: ScrollHandle,
    _subscription: Subscription,
}

impl ProxiesView {
    /// Inspect the group's current snapshot without starting a probe.
    pub fn open_group_details(&self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let sheet = cx.new(|cx: &mut Context<GroupDetails>| {
            let subscription = cx.subscribe(&store, |_, _, ev: &DomainChanged, cx| {
                if matches!(
                    ev.0,
                    DomainKind::Proxies | DomainKind::Settings | DomainKind::Runtime
                ) {
                    cx.notify();
                }
            });
            GroupDetails {
                store,
                name: name.into(),
                commands: self.commands.clone(),
                probe: None,
                scroll: ScrollHandle::new(),
                _subscription: subscription,
            }
        });
        self.shell.open_sheet(
            SideSheetSpec::new(
                rust_i18n::t!("proxies.details.title", group = name).into_owned(),
                sheet.into(),
            )
            .width(px(460.)),
            window,
            cx,
        );
    }
}

fn row(label: impl Into<String>, value: impl Into<String>) -> SegmentedRow {
    SegmentedRow::new()
        .padding_x(px(16.))
        .padding_y(px(14.))
        .child(
            div()
                .flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(18.))
                .child(div().flex_none().child(Text::body_medium(label.into())))
                .child(
                    div()
                        .min_w_0()
                        .child(Text::body_medium(value.into()).emphasized(true).wrap()),
                ),
        )
}

fn route(group: &ProxyGroup, close_connections: bool) -> SegmentedGroup {
    let mut rows = SegmentedGroup::new().row(row(
        rust_i18n::t!("proxies.details.strategy"),
        localized_group_kind(&group.kind),
    ));
    if is_group_fixed(group) || is_group_pinnable(&group.kind) {
        let pin = group
            .fixed
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| rust_i18n::t!("proxies.details.automatic").into_owned());
        rows = rows.row(row(rust_i18n::t!("proxies.details.pin"), pin));
    }
    if is_group_clickable(&group.kind) || is_group_fixed(group) {
        let mode = if close_connections {
            rust_i18n::t!("proxies.details.disconnect")
        } else {
            rust_i18n::t!("proxies.details.keep")
        };
        rows = rows.row(row(rust_i18n::t!("proxies.details.switching"), mode));
    }
    rows
}

fn chain_rows(group: &ProxyGroup, proxies: &ProxiesSlice) -> SegmentedGroup {
    let mut rows = SegmentedGroup::new();
    for (index, (kind, name)) in chain::trace(group, proxies).into_iter().enumerate() {
        let (label, id) = match kind {
            Kind::Group => (rust_i18n::t!("proxies.details.group"), "chain-group"),
            Kind::Node => (rust_i18n::t!("proxies.details.node"), "chain-node"),
            Kind::Dialer => (rust_i18n::t!("proxies.details.relay"), "chain-relay"),
            Kind::Builtin => (rust_i18n::t!("proxies.details.builtin"), "chain-builtin"),
            Kind::Unselected => (rust_i18n::t!("proxies.details.empty"), "chain-empty"),
            Kind::Missing => (rust_i18n::t!("proxies.details.missing"), "chain-missing"),
            Kind::Cycle => (rust_i18n::t!("proxies.details.cycle"), "chain-cycle"),
            Kind::Limit => (rust_i18n::t!("proxies.details.limit"), "chain-limit"),
        };
        rows = rows.row(row(format!("{:02}  {label}", index + 1), name).id((id, index)));
    }
    rows
}

fn last_test(group: &ProxyGroup, proxies: &ProxiesSlice) -> Option<SegmentedGroup> {
    let selection = group.now.as_deref()?;
    let leaf = resolve_group_leaf(selection, &proxies.groups)?;
    let node = proxies.nodes.get(leaf)?;
    let mut rows = SegmentedGroup::new();
    let status = match node.effective_delay_state() {
        ProxyDelayState::Measured { delay_ms } => format!("{delay_ms} ms"),
        ProxyDelayState::Timeout => rust_i18n::t!("proxies.delay.timeout").into_owned(),
        ProxyDelayState::Error => rust_i18n::t!("proxies.delay.error").into_owned(),
        ProxyDelayState::Untested => rust_i18n::t!("proxies.details.untested").into_owned(),
    };
    rows = rows.row(row(rust_i18n::t!("proxies.details.latest"), status));
    if let Some(timestamp) = node.delay_tested_at_unix_secs {
        let mut time = format_unix_datetime(timestamp);
        if is_delay_stale(Some(timestamp), current_unix_secs()) {
            time = format!("{time} · {}", rust_i18n::t!("proxies.details.stale"));
        }
        rows = rows.row(row(rust_i18n::t!("proxies.details.time"), time));
    }
    Some(rows)
}

impl Render for GroupDetails {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let key = probe::Key::current(self.store.read(cx), &self.name);
        if self.probe.as_ref().map(|panel| &panel.read(cx).key) != key.as_ref() {
            self.probe = key
                .map(|key| cx.new(|cx| probe::Panel::new(key, self.commands.clone(), window, cx)));
        }
        let store = self.store.read(cx);
        let proxies = store.proxies();
        let settings = &store.settings().syncable;
        let mut body = SheetBody::new();
        if let Some(group) = proxies.groups.iter().find(|g| g.name == self.name) {
            let fallback = resolve_delay_test_url(&settings.default_delay_test_url);
            let target = delay_probe_origin(group.effective_test_url(&fallback))
                .unwrap_or_else(|| "—".into());
            body = body
                .child(route(group, settings.auto_close_connections))
                .child(chain_rows(group, proxies));
            if let Some(panel) = &self.probe {
                body = body.child(panel.clone());
            }
            if let Some(test) = last_test(group, proxies) {
                body = body.child(test);
            }
            body = body.child(
                SegmentedGroup::new().row(row(rust_i18n::t!("proxies.details.target"), target)),
            );
        } else {
            body = body.child(Text::body_medium(
                rust_i18n::t!("proxies.details.unavailable").into_owned(),
            ));
        }
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("group-details-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(body),
            )
            .child(Scrollbar::vertical("group-details-scrollbar", &self.scroll))
    }
}
