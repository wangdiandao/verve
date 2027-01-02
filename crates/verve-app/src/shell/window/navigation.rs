//! Guarded routing and lifetime of the single mounted feature view.

use crate::bridge::{CommandDispatcher, UiStore};
use crate::features::activity::ActivityView;
use crate::features::overview::OverviewView;
use crate::features::profiles::ProfilesView;
use crate::features::proxies::ProxiesView;
use crate::features::settings::{SettingsCategory, SettingsTarget, SettingsView};
use gpui::{AnyElement, App, AppContext, Context, Entity, IntoElement, ParentElement, Window};
use verve_ui_kit::SharedAxisTransition;

use super::{ActiveAppShell, AppShell};
use crate::shell::nav::{RouteId, route_registry};
use crate::shell::sheet_host::{
    ConfirmDialogHost, ConfirmDialogSpec, ModalDialogHost, ShellHandle, SideSheetHost,
};

#[derive(Clone)]
enum Destination {
    Route(RouteId),
    ProxyGroup(String),
    Profile(String),
    Import { local: bool },
    Settings(SettingsTarget),
}

impl Destination {
    fn route(&self) -> RouteId {
        match self {
            Self::Route(route) => *route,
            Self::ProxyGroup(_) => RouteId::Proxies,
            Self::Profile(_) | Self::Import { .. } => RouteId::Profiles,
            Self::Settings(_) => RouteId::Settings,
        }
    }
}

pub(super) fn route_index(route: RouteId) -> usize {
    route_registry()
        .iter()
        .position(|entry| entry.route == route)
        .expect("registered shell route")
}

enum ActiveRouteView {
    Overview(Entity<OverviewView>),
    Proxies(Entity<ProxiesView>),
    Profiles(Entity<ProfilesView>),
    Activity(Entity<ActivityView>),
    Settings(Entity<SettingsView>),
}

impl ActiveRouteView {
    fn route(&self) -> RouteId {
        match self {
            Self::Overview(_) => RouteId::Overview,
            Self::Proxies(_) => RouteId::Proxies,
            Self::Profiles(_) => RouteId::Profiles,
            Self::Activity(_) => RouteId::Activity,
            Self::Settings(_) => RouteId::Settings,
        }
    }

    fn element(&self) -> AnyElement {
        match self {
            Self::Overview(view) => view.clone().into_any_element(),
            Self::Proxies(view) => view.clone().into_any_element(),
            Self::Profiles(view) => view.clone().into_any_element(),
            Self::Activity(view) => view.clone().into_any_element(),
            Self::Settings(view) => view.clone().into_any_element(),
        }
    }

    fn mount(
        target: &Destination,
        store: &Entity<UiStore>,
        commands: &CommandDispatcher,
        shell: &ShellHandle,
        cx: &mut Context<AppShell>,
    ) -> Self {
        let store = store.clone();
        let commands = commands.clone();
        let shell = shell.clone();

        match target.route() {
            RouteId::Overview => ActiveRouteView::Overview(
                cx.new(|cx| OverviewView::new(store, commands, shell, cx)),
            ),
            RouteId::Proxies => {
                ActiveRouteView::Proxies(cx.new(|cx| ProxiesView::new(store, commands, shell, cx)))
            }
            RouteId::Profiles => ActiveRouteView::Profiles(
                cx.new(|cx| ProfilesView::new(store, commands, shell, cx)),
            ),
            RouteId::Activity => ActiveRouteView::Activity(
                cx.new(|cx| ActivityView::new(store, commands, shell, cx)),
            ),

            RouteId::Settings => Self::Settings(cx.new(|cx| match target {
                Destination::Settings(target) => {
                    SettingsView::with_category(store, commands, shell, target.category(), cx)
                }
                _ => SettingsView::new(store, commands, shell, cx),
            })),
        }
    }

    fn notify(&self, cx: &mut App) {
        match self {
            Self::Overview(view) => view.update(cx, |_, cx| cx.notify()),
            Self::Proxies(view) => view.update(cx, |_, cx| cx.notify()),
            Self::Profiles(view) => view.update(cx, |_, cx| cx.notify()),
            Self::Activity(view) => view.update(cx, |_, cx| cx.notify()),
            Self::Settings(view) => view.update(cx, |_, cx| cx.notify()),
        }
    }
}

pub(super) struct Outlet {
    view: ActiveRouteView,
    direction: i8,
    sequence: u64,
}

impl Outlet {
    pub(super) fn new(
        store: &Entity<UiStore>,
        commands: &CommandDispatcher,
        shell: &ShellHandle,
        cx: &mut Context<AppShell>,
    ) -> Self {
        Self {
            view: ActiveRouteView::mount(
                &Destination::Route(RouteId::Overview),
                store,
                commands,
                shell,
                cx,
            ),
            direction: 0,
            sequence: 0,
        }
    }

    pub(super) fn notify(&self, cx: &mut App) {
        self.view.notify(cx);
    }

    pub(super) fn element(&self) -> SharedAxisTransition {
        SharedAxisTransition::new(
            ("verve-shell-route-axis", self.sequence as usize),
            self.direction,
        )
        .fill_parent(true)
        .animate_on_mount(self.sequence > 0)
        .child(self.view.element())
    }

    fn replace(&mut self, view: ActiveRouteView) {
        self.direction = if route_index(view.route()) > route_index(self.view.route()) {
            1
        } else {
            -1
        };
        self.sequence = self.sequence.wrapping_add(1).max(1);
        self.view = view;
    }
}

impl AppShell {
    pub(super) fn build_shell_handle(
        sheet_host: &Entity<SideSheetHost>,
        confirm_host: &Entity<ConfirmDialogHost>,
        modal_host: &Entity<ModalDialogHost>,
        cx: &mut Context<Self>,
    ) -> ShellHandle {
        let weak_shell = cx.weak_entity();
        let weak_shell_proxy = weak_shell.clone();
        let weak_shell_profile = weak_shell.clone();
        cx.set_global(ActiveAppShell(weak_shell.clone()));
        ShellHandle::new(
            sheet_host.downgrade(),
            confirm_host.downgrade(),
            modal_host.downgrade(),
            move |route, window, cx| {
                let _ = weak_shell.update(cx, |shell, cx| {
                    shell.navigate(route, window, cx);
                });
            },
            move |group_name, window, cx| {
                let _ = weak_shell_proxy.update(cx, |shell, cx| {
                    shell.navigate_to_proxy_group(group_name, window, cx);
                });
            },
        )
        .with_profile_navigator(move |profile_id, window, cx| {
            let _ = weak_shell_profile.update(cx, |shell, cx| {
                shell.navigate_to_profile(profile_id, window, cx);
            });
        })
    }

    /// Returns the currently active [`RouteId`].
    pub fn active_route(&self) -> RouteId {
        self.outlet.view.route()
    }

    /// Switches the active route, consulting any open side sheet's `before_close` guard first so
    /// unsaved drafts prompt before discarding.
    pub fn navigate(&mut self, route: RouteId, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_route() != route {
            self.request_navigation(Destination::Route(route), window, cx);
        }
    }

    pub(super) fn open_profile_import(
        &mut self,
        local: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_navigation(Destination::Import { local }, window, cx);
    }

    /// Navigates to [`RouteId::Proxies`] and expands, highlights, and scrolls to `group_name`,
    /// consulting any open side sheet's `before_close` guard first.
    pub fn navigate_to_proxy_group(
        &mut self,
        group_name: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_navigation(Destination::ProxyGroup(group_name.into()), window, cx);
    }

    /// Navigates to [`RouteId::Profiles`] and highlights `profile_id`, consulting any open side
    /// sheet's `before_close` guard first.
    pub fn navigate_to_profile(
        &mut self,
        profile_id: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_navigation(Destination::Profile(profile_id.into()), window, cx);
    }

    /// Returns the active [`ProfilesView`] entity when mounted on [`RouteId::Profiles`].
    pub fn active_profiles_view(&self) -> Option<Entity<ProfilesView>> {
        match &self.outlet.view {
            ActiveRouteView::Profiles(view) => Some(view.clone()),
            _ => None,
        }
    }

    /// Returns the active [`ProxiesView`] entity when mounted on [`RouteId::Proxies`].
    pub fn active_proxies_view(&self) -> Option<Entity<ProxiesView>> {
        match &self.outlet.view {
            ActiveRouteView::Proxies(view) => Some(view.clone()),
            _ => None,
        }
    }

    /// Returns the active [`ActivityView`] entity when mounted on [`RouteId::Activity`].
    pub fn active_activity_view(&self) -> Option<Entity<ActivityView>> {
        match &self.outlet.view {
            ActiveRouteView::Activity(view) => Some(view.clone()),
            _ => None,
        }
    }

    /// Returns the mounted settings page, including its local drafts.
    pub fn active_settings_view(&self) -> Option<Entity<SettingsView>> {
        match &self.outlet.view {
            ActiveRouteView::Settings(view) => Some(view.clone()),
            _ => None,
        }
    }

    /// Navigates to [`RouteId::Settings`] and selects `category`, consulting any open side
    /// sheet's `before_close` guard first.
    pub fn navigate_to_settings_category(
        &mut self,
        category: SettingsCategory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_settings(SettingsTarget::Category(category), window, cx);
    }

    pub(super) fn navigate_settings(
        &mut self,
        target: SettingsTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_navigation(Destination::Settings(target), window, cx);
    }

    fn request_navigation(
        &mut self,
        target: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.weak_entity();
        let deferred = target.clone();
        let allowed = self.sheet_host.update(cx, |host, cx| {
            host.request_close_or_defer(
                move |window, cx| {
                    let _ = weak.update(cx, |shell, cx| {
                        shell.after_sheet_close(deferred, window, cx)
                    });
                },
                window,
                cx,
            )
        });
        if allowed {
            self.after_sheet_close(target, window, cx);
        }
    }

    fn after_sheet_close(
        &mut self,
        target: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target.route() != RouteId::Settings
            && let Some(settings) = self.active_settings_view()
            && let Some(categories) = settings.read(cx).unsaved_categories()
        {
            let source = settings.entity_id();
            let shell = cx.weak_entity();
            self.shell_handle.open_confirm(
                ConfirmDialogSpec::discard_changes(categories, move |window, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        if shell
                            .active_settings_view()
                            .is_some_and(|view| view.entity_id() == source)
                        {
                            shell.apply_navigation(target.clone(), window, cx);
                        }
                    });
                }),
                window,
                cx,
            );
            return;
        }
        self.apply_navigation(target, window, cx);
    }

    fn apply_navigation(
        &mut self,
        target: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Check at confirmation time too. Another request may have changed the mounted view.
        if self.active_route() != target.route() {
            let view = ActiveRouteView::mount(
                &target,
                &self.store,
                &self.commands,
                &self.shell_handle,
                cx,
            );
            self.outlet.replace(view);
        }
        match target {
            Destination::Route(_) => {}
            Destination::ProxyGroup(name) => {
                if let Some(view) = self.active_proxies_view() {
                    view.update(cx, |proxies, cx| proxies.focus_group(&name, window, cx));
                }
            }
            Destination::Profile(id) => {
                if let Some(view) = self.active_profiles_view() {
                    view.update(cx, |profiles, cx| profiles.focus_profile(&id, window, cx));
                }
            }
            Destination::Import { local } => {
                if let Some(view) = self.active_profiles_view() {
                    view.update(cx, |profiles, cx| {
                        if local {
                            profiles.open_new_local_sheet(window, cx);
                        } else {
                            profiles.focus_subscription_input(window, cx);
                        }
                    });
                }
            }
            Destination::Settings(target) => {
                if let Some(view) = self.active_settings_view() {
                    view.update(cx, |settings, cx| settings.reveal(target, cx));
                }
            }
        }
        cx.notify();
    }
}
