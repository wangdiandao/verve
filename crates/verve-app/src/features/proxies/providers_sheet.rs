//! Scoped right-hand side sheet for inspecting, health-checking, and updating
//! external proxy providers (`ProxiesSlice::providers`).

use std::collections::{BTreeSet, HashSet};
use std::time::Duration;

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use gpui_material::{Button, ButtonVariant, ControlSize, IconButton, LinearProgress, SemanticTone};
use gpui_material_symbols::Symbol;
use verve_core::DomainKind;
use verve_core::kernel::{ProviderKind, ProxyNode, ProxyProviderInfo};
use verve_ui_kit::{
    EmptyState, LatencyBadge, SheetBody, ThemeTokens, format_bytes, format_unix_date, theme_tokens,
};

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::symbol_icon;

use super::model::{resolve_delay_test_timeout, resolve_delay_test_url};

fn quota_tone(fraction: f32) -> SemanticTone {
    if fraction >= 0.95 {
        SemanticTone::Danger
    } else if fraction >= 0.80 {
        SemanticTone::Warning
    } else {
        SemanticTone::Default
    }
}

fn dispatch_update_all(commands: &CommandDispatcher) {
    commands.update_all_providers(ProviderKind::Proxy);
    commands.notify_info(rust_i18n::t!("proxies.providers.updating_all_toast").into_owned());
}

fn dispatch_update_provider(commands: &CommandDispatcher, name: String) {
    commands.update_provider(ProviderKind::Proxy, name.clone());
    commands.notify_info(
        rust_i18n::t!("proxies.providers.updating_toast", name = name.as_str()).into_owned(),
    );
}

fn dispatch_health_check_provider(
    commands: &CommandDispatcher,
    name: String,
    delay_url: String,
    delay_timeout: Duration,
) {
    commands.health_check_proxy_provider(name.clone(), delay_url, delay_timeout);
    commands.notify_info(
        rust_i18n::t!(
            "proxies.providers.health_checking_toast",
            name = name.as_str()
        )
        .into_owned(),
    );
}

/// Scoped side sheet displaying external proxy providers, subscription quotas,
/// per-provider node latencies, and health-check / update actions.
pub struct ProxyProvidersSheet {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    expanded_providers: HashSet<String>,
    _store_sub: Subscription,
}

impl ProxyProvidersSheet {
    /// Creates a new [`ProxyProvidersSheet`] subscribed to `Proxies`, `Runtime`, and `Settings`.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_sub = cx.subscribe(&store, |_, _, ev: &DomainChanged, cx| {
            if matches!(
                ev.0,
                DomainKind::Proxies | DomainKind::Runtime | DomainKind::Settings
            ) {
                cx.notify();
            }
        });
        Self {
            store,
            commands,
            expanded_providers: HashSet::new(),
            _store_sub: store_sub,
        }
    }

    /// Returns `true` when the node list for `provider_name` is currently expanded.
    pub fn is_provider_expanded(&self, provider_name: &str) -> bool {
        self.expanded_providers.contains(provider_name)
    }

    /// Toggles the expanded/collapsed state of `provider_name`'s node list.
    pub fn toggle_provider_expanded(
        &mut self,
        provider_name: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let name = provider_name.into();
        if !self.expanded_providers.remove(&name) {
            self.expanded_providers.insert(name);
        }
        cx.notify();
    }

    /// Dispatches an update for all external proxy providers and emits a toast.
    pub fn update_all_providers(&self) {
        dispatch_update_all(&self.commands);
    }

    /// Dispatches an update for a single external proxy provider and emits a toast.
    pub fn update_provider(&self, name: impl Into<String>) {
        dispatch_update_provider(&self.commands, name.into());
    }

    /// Dispatches a health check for a single external proxy provider and emits a toast.
    pub fn health_check_provider(&self, name: impl Into<String>, cx: &App) {
        let syncable = &self.store.read(cx).settings().syncable;
        let delay_url = resolve_delay_test_url(&syncable.default_delay_test_url);
        let delay_timeout = resolve_delay_test_timeout(syncable.default_delay_test_timeout_ms);
        dispatch_health_check_provider(&self.commands, name.into(), delay_url, delay_timeout);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_provider_card(
        &self,
        idx: usize,
        provider: &ProxyProviderInfo,
        nodes: &std::collections::BTreeMap<String, ProxyNode>,
        delay_testing: &BTreeSet<String>,
        kernel_running: bool,
        delay_url: &str,
        delay_timeout: Duration,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = provider.name.clone();
        let is_expanded = self.is_provider_expanded(&name);

        let health_cmd = self.commands.clone();
        let health_name = name.clone();
        let health_url = delay_url.to_owned();
        let health_btn = IconButton::new(
            SharedString::from(format!("proxy-provider-health-{idx}")),
            rust_i18n::t!(
                "proxies.providers.health_check_tooltip",
                name = name.as_str()
            )
            .into_owned(),
            symbol_icon(Symbol::SPEED),
        )
        .size(ControlSize::ExtraSmall)
        .disabled(!kernel_running)
        .on_activate(move |_, _| {
            dispatch_health_check_provider(
                &health_cmd,
                health_name.clone(),
                health_url.clone(),
                delay_timeout,
            );
        });

        let update_cmd = self.commands.clone();
        let update_name = name.clone();
        let update_btn = IconButton::new(
            SharedString::from(format!("proxy-provider-update-{idx}")),
            rust_i18n::t!("proxies.providers.update_tooltip", name = name.as_str()).into_owned(),
            symbol_icon(Symbol::REFRESH),
        )
        .size(ControlSize::ExtraSmall)
        .disabled(!kernel_running)
        .on_activate(move |_, _| {
            dispatch_update_provider(&update_cmd, update_name.clone());
        });

        let top_row = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tokens.on_surface)
                            .child(name.clone()),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(tokens.secondary_container)
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_secondary_container)
                            .child(provider.vehicle_type.clone()),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(tokens.surface_container_high)
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child(
                                rust_i18n::t!(
                                    "proxies.providers.node_count",
                                    count = provider.proxies.len()
                                )
                                .into_owned(),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(2.0))
                    .child(health_btn)
                    .child(update_btn),
            );

        let mut card = div()
            .id(SharedString::from(format!("proxy-provider-card-{idx}")))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(14.0))
            .rounded(px(16.0))
            .bg(tokens.surface_container)
            .border_1()
            .border_color(tokens.outline_variant)
            .child(top_row);

        if let Some(updated_at) = provider
            .updated_at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            card = card.child(div().text_xs().text_color(tokens.on_surface_variant).child(
                rust_i18n::t!("proxies.providers.updated_at", time = updated_at).into_owned(),
            ));
        }

        if let Some(total) = provider.subscription_total {
            let used = provider
                .subscription_upload
                .unwrap_or(0)
                .saturating_add(provider.subscription_download.unwrap_or(0));
            let fraction = if total > 0 {
                (used as f64 / total as f64).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };

            let mut usage_meta = div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.on_surface)
                        .child(
                            rust_i18n::t!(
                                "proxies.providers.quota_used_total",
                                used = format_bytes(used),
                                total = format_bytes(total)
                            )
                            .into_owned(),
                        ),
                );

            if let Some(expire) = provider.subscription_expire.filter(|&ts| ts > 0) {
                usage_meta = usage_meta.child(
                    div().text_xs().text_color(tokens.on_surface_variant).child(
                        rust_i18n::t!(
                            "proxies.providers.expires_on",
                            date = format_unix_date(expire)
                        )
                        .into_owned(),
                    ),
                );
            }

            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(usage_meta)
                    .child(
                        LinearProgress::new(
                            ("proxy-provider-quota", idx),
                            rust_i18n::t!("proxies.providers.quota_label").into_owned(),
                        )
                        .value(fraction)
                        .tone(quota_tone(fraction)),
                    ),
            );
        }

        if !provider.proxies.is_empty() {
            let toggle_view = cx.weak_entity();
            let toggle_name = name.clone();
            let chevron = if is_expanded {
                Symbol::EXPAND_MORE
            } else {
                Symbol::CHEVRON_RIGHT
            };
            let toggle_label = if is_expanded {
                rust_i18n::t!(
                    "proxies.providers.hide_nodes",
                    count = provider.proxies.len()
                )
                .into_owned()
            } else {
                rust_i18n::t!(
                    "proxies.providers.show_nodes",
                    count = provider.proxies.len()
                )
                .into_owned()
            };

            card = card.child(
                div()
                    .id(SharedString::from(format!(
                        "proxy-provider-nodes-toggle-{idx}"
                    )))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .py(px(2.0))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.primary)
                    .on_click(move |_, _, cx| {
                        let _ = toggle_view.update(cx, |this, cx| {
                            this.toggle_provider_expanded(toggle_name.clone(), cx);
                        });
                    })
                    .child(symbol_icon(chevron).size(px(16.0)))
                    .child(toggle_label),
            );

            if is_expanded {
                let mut node_list = div().flex().flex_col().gap(px(6.0)).w_full();
                for (node_idx, node_name) in provider.proxies.iter().enumerate() {
                    let delay = nodes
                        .get(node_name.as_str())
                        .and_then(|node| node.latest_delay_ms);
                    let testing = delay_testing.contains(node_name.as_str());
                    node_list = node_list.child(
                        div()
                            .id(SharedString::from(format!(
                                "proxy-provider-node-{idx}-{node_idx}"
                            )))
                            .w_full()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(tokens.surface_container_low)
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(tokens.on_surface)
                                    .child(node_name.clone()),
                            )
                            .child(LatencyBadge::new(delay).testing(testing)),
                    );
                }
                card = card.child(node_list);
            }
        }

        card.into_any_element()
    }
}

impl Render for ProxyProvidersSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let store = self.store.read(cx);
        let runtime = store.runtime().clone();
        let proxies = store.proxies().clone();
        let settings = store.settings().clone();
        let delay_url = resolve_delay_test_url(&settings.syncable.default_delay_test_url);
        let delay_timeout =
            resolve_delay_test_timeout(settings.syncable.default_delay_test_timeout_ms);

        let update_all_cmd = self.commands.clone();
        let update_all_btn = Button::new(
            "proxy-providers-update-all",
            rust_i18n::t!("proxies.providers.update_all").into_owned(),
        )
        .size(ControlSize::Small)
        .variant(ButtonVariant::FilledTonal)
        .leading_icon(symbol_icon(Symbol::REFRESH))
        .disabled(proxies.providers.is_empty() || !runtime.kernel_running)
        .on_activate(move |_, _| {
            dispatch_update_all(&update_all_cmd);
        });

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.on_surface_variant)
                    .child(
                        rust_i18n::t!(
                            "proxies.providers.count_summary",
                            count = proxies.providers.len()
                        )
                        .into_owned(),
                    ),
            )
            .child(update_all_btn);

        let mut body = SheetBody::new().child(header);

        if proxies.providers.is_empty() {
            return div().id("proxy-providers-sheet").w_full().child(
                body.child(
                    EmptyState::new(rust_i18n::t!("proxies.providers.empty").into_owned(), "")
                        .borderless(),
                ),
            );
        }

        for (idx, provider) in proxies.providers.iter().enumerate() {
            body = body.child(self.render_provider_card(
                idx,
                provider,
                &proxies.nodes,
                &proxies.delay_testing,
                runtime.kernel_running,
                &delay_url,
                delay_timeout,
                &tokens,
                cx,
            ));
        }

        div().id("proxy-providers-sheet").w_full().child(body)
    }
}
