//! Scoped floating right-hand side sheet for inspecting, health-checking, and updating
//! external proxy providers (`ProxiesSlice::providers`) using M3 Expressive segmented containment,
//! wavy subscription quota progress, and 7-shape morphing loaders.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

/// Number of provider nodes rendered per page when an external provider is expanded,
/// avoiding building thousands of eager GPUI divs for large subscriptions.
pub const PROVIDER_NODES_PAGE_SIZE: usize = 60;

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt as _;
use gpui_material::theme::ColorRole;
use gpui_material::{Button, ControlSize, IconButton, Scrollbar, SemanticTone, Text, Tooltip};
use gpui_material_symbols::Symbol;
use verve_core::kernel::{ProviderKind, ProxyNode, ProxyProviderInfo};
use verve_core::{CoreError, DomainKind};
use verve_ui_kit::{
    AnimatedChevron, DisclosureReveal, EmptyCanvas, LatencyBadge, MorphLoader, SegmentedGroup,
    SegmentedPosition, SegmentedRow, SheetBody, ThemeTokens, TonalPill, TonalPillTone,
    WavyQuotaBar, format_bytes, format_unix_date, theme_tokens,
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

fn quota_pill_tone(fraction: f32) -> TonalPillTone {
    if fraction >= 0.95 {
        TonalPillTone::Error
    } else if fraction >= 0.80 {
        TonalPillTone::Warning
    } else {
        TonalPillTone::Primary
    }
}

fn vehicle_pill_tone(vehicle_type: &str) -> TonalPillTone {
    if vehicle_type.eq_ignore_ascii_case("http") || vehicle_type.eq_ignore_ascii_case("https") {
        TonalPillTone::Primary
    } else if vehicle_type.eq_ignore_ascii_case("file") {
        TonalPillTone::Secondary
    } else {
        TonalPillTone::Neutral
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
    scroll: ScrollHandle,
    expanded_providers: HashSet<String>,
    expanded_node_limits: HashMap<String, usize>,
    updating_providers: HashSet<String>,
    updating_all: bool,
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
            scroll: ScrollHandle::new(),
            expanded_providers: HashSet::new(),
            expanded_node_limits: HashMap::new(),
            updating_providers: HashSet::new(),
            updating_all: false,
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
        if self.expanded_providers.remove(&name) {
            self.expanded_node_limits.remove(&name);
        } else {
            self.expanded_node_limits
                .insert(name.clone(), PROVIDER_NODES_PAGE_SIZE);
            self.expanded_providers.insert(name);
        }
        cx.notify();
    }

    /// Returns how many nodes are currently shown for an expanded provider.
    pub fn visible_node_limit(&self, provider_name: &str) -> usize {
        self.expanded_node_limits
            .get(provider_name)
            .copied()
            .unwrap_or(PROVIDER_NODES_PAGE_SIZE)
    }

    /// Reveals the next page of nodes for `provider_name`.
    pub fn show_more_provider_nodes(
        &mut self,
        provider_name: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let name = provider_name.into();
        let entry = self
            .expanded_node_limits
            .entry(name)
            .or_insert(PROVIDER_NODES_PAGE_SIZE);
        *entry = entry.saturating_add(PROVIDER_NODES_PAGE_SIZE);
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

    fn trigger_update_all(&mut self, cx: &mut Context<Self>) {
        if self.updating_all {
            return;
        }
        self.updating_all = true;
        self.commands
            .notify_info(rust_i18n::t!("proxies.providers.updating_all_toast").into_owned());
        cx.notify();

        let bus = self.commands.bus().clone();
        let commands = self.commands.clone();
        let join = self
            .commands
            .tokio_handle()
            .spawn(async move { bus.update_all_providers(ProviderKind::Proxy).await });
        cx.spawn(async move |this, cx| {
            match join.await {
                Ok(Ok(report)) => {
                    if let Some((name, err)) = report.failed.first() {
                        tracing::warn!(
                            command = "update_all_providers",
                            provider = %name,
                            failed = report.failed.len(),
                            error = %err,
                            "one or more proxy providers failed to update"
                        );
                        commands.notify_error(format!("{name}: {err}"));
                    }
                }
                Ok(Err(err)) => {
                    tracing::warn!(
                        command = "update_all_providers",
                        error = %err,
                        "coordinator command failed"
                    );
                    commands.notify_core_error(&err);
                }
                Err(join_err) => {
                    tracing::error!(
                        command = "update_all_providers",
                        is_panic = join_err.is_panic(),
                        error = %join_err,
                        "coordinator command task failed"
                    );
                    commands.notify_core_error(&CoreError::ChannelClosed);
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.updating_all = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn trigger_update_provider(&mut self, name: String, cx: &mut Context<Self>) {
        if self.updating_all || !self.updating_providers.insert(name.clone()) {
            return;
        }
        self.commands.notify_info(
            rust_i18n::t!("proxies.providers.updating_toast", name = name.as_str()).into_owned(),
        );
        cx.notify();

        let bus = self.commands.bus().clone();
        let commands = self.commands.clone();
        let provider_name = name.clone();
        let join = self.commands.tokio_handle().spawn(async move {
            bus.update_provider(ProviderKind::Proxy, provider_name)
                .await
        });
        cx.spawn(async move |this, cx| {
            match join.await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    tracing::warn!(
                        command = "update_provider",
                        error = %err,
                        "coordinator command failed"
                    );
                    commands.notify_core_error(&err);
                }
                Err(join_err) => {
                    tracing::error!(
                        command = "update_provider",
                        is_panic = join_err.is_panic(),
                        error = %join_err,
                        "coordinator command task failed"
                    );
                    commands.notify_core_error(&CoreError::ChannelClosed);
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.updating_providers.remove(&name);
                cx.notify();
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn render_provider_row(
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
    ) -> SegmentedRow {
        let name = provider.name.clone();
        let is_expanded = self.is_provider_expanded(&name);
        let is_updating = self.updating_all || self.updating_providers.contains(&name);
        let is_health_checking = provider
            .proxies
            .iter()
            .any(|node_name| delay_testing.contains(node_name.as_str()));

        let health_cmd = self.commands.clone();
        let health_name = name.clone();
        let health_url = delay_url.to_owned();
        let health_tooltip = rust_i18n::t!(
            "proxies.providers.health_check_tooltip",
            name = name.as_str()
        )
        .into_owned();
        let health_icon: AnyElement = if is_health_checking {
            MorphLoader::new(
                ("proxy-provider-health-loader", idx),
                health_tooltip.clone(),
            )
            .size(px(16.0))
            .into_any_element()
        } else {
            symbol_icon(Symbol::SPEED).into_any_element()
        };
        let health_btn = Tooltip::plain(
            SharedString::from(format!("proxy-provider-health-{idx}-tip")),
            IconButton::tonal(
                SharedString::from(format!("proxy-provider-health-{idx}")),
                health_tooltip.clone(),
                health_icon,
            )
            .size(ControlSize::ExtraSmall)
            .disabled(!kernel_running || is_health_checking)
            .on_activate(move |_, _| {
                dispatch_health_check_provider(
                    &health_cmd,
                    health_name.clone(),
                    health_url.clone(),
                    delay_timeout,
                );
            }),
            health_tooltip,
        );

        let update_view = cx.weak_entity();
        let update_name = name.clone();
        let update_tooltip =
            rust_i18n::t!("proxies.providers.update_tooltip", name = name.as_str()).into_owned();
        let update_icon: AnyElement = if is_updating {
            MorphLoader::new(
                ("proxy-provider-update-loader", idx),
                update_tooltip.clone(),
            )
            .size(px(16.0))
            .into_any_element()
        } else {
            symbol_icon(Symbol::REFRESH).into_any_element()
        };
        let update_btn = Tooltip::plain(
            SharedString::from(format!("proxy-provider-update-{idx}-tip")),
            IconButton::tonal(
                SharedString::from(format!("proxy-provider-update-{idx}")),
                update_tooltip.clone(),
                update_icon,
            )
            .size(ControlSize::ExtraSmall)
            .disabled(!kernel_running || is_updating)
            .on_activate(move |_, cx| {
                let _ = update_view.update(cx, |this, cx| {
                    this.trigger_update_provider(update_name.clone(), cx);
                });
            }),
            update_tooltip,
        );

        let top_row = div()
            .w_full()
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
                        div().min_w_0().max_w_full().child(
                            Text::title_medium(name.clone())
                                .emphasized(true)
                                .truncate_to_container()
                                .color(ColorRole::OnSurface),
                        ),
                    )
                    .child(
                        TonalPill::new(provider.vehicle_type.clone())
                            .tone(vehicle_pill_tone(&provider.vehicle_type)),
                    )
                    .child(
                        TonalPill::new(
                            rust_i18n::t!(
                                "proxies.providers.node_count",
                                count = provider.proxies.len()
                            )
                            .into_owned(),
                        )
                        .tone(TonalPillTone::Neutral),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(4.0))
                    .child(health_btn)
                    .child(update_btn),
            );

        let mut content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(top_row);

        let updated_at = provider
            .updated_at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let expire_ts = provider.subscription_expire.filter(|&ts| ts > 0);
        if updated_at.is_some() || expire_ts.is_some() {
            let mut pills = div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0));
            if let Some(ts) = updated_at {
                pills = pills.child(
                    TonalPill::new(
                        rust_i18n::t!("proxies.providers.updated_at", time = ts).into_owned(),
                    )
                    .tone(TonalPillTone::Neutral)
                    .leading_icon(symbol_icon(Symbol::SCHEDULE).size(px(13.0))),
                );
            }
            if let Some(expire) = expire_ts {
                pills = pills.child(
                    TonalPill::new(
                        rust_i18n::t!(
                            "proxies.providers.expires_on",
                            date = format_unix_date(expire)
                        )
                        .into_owned(),
                    )
                    .tone(TonalPillTone::Secondary)
                    .leading_icon(symbol_icon(Symbol::EVENT).size(px(13.0))),
                );
            }
            content = content.child(pills);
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
            let percent = (fraction * 100.0).round() as u32;

            let usage_meta = div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    Text::label_medium(
                        rust_i18n::t!(
                            "proxies.providers.quota_used_total",
                            used = format_bytes(used),
                            total = format_bytes(total)
                        )
                        .into_owned(),
                    )
                    .emphasized(true)
                    .color(ColorRole::OnSurface),
                )
                .child(TonalPill::new(format!("{percent}%")).tone(quota_pill_tone(fraction)));

            content = content.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(usage_meta)
                    .child(
                        WavyQuotaBar::new(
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

            content = content.child(
                div()
                    .id(SharedString::from(format!(
                        "proxy-provider-nodes-toggle-{idx}"
                    )))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .py(px(4.0))
                    .px(px(10.0))
                    .rounded_full()
                    .bg(tokens.surface_container_high)
                    .cursor_pointer()
                    .text_color(tokens.primary)
                    .on_click(move |_, _, cx| {
                        let _ = toggle_view.update(cx, |this, cx| {
                            this.toggle_provider_expanded(toggle_name.clone(), cx);
                        });
                    })
                    .child(
                        AnimatedChevron::new(
                            SharedString::from(format!("proxy-provider-chevron-{name}")),
                            is_expanded,
                        )
                        .size(px(16.0))
                        .color(tokens.primary),
                    )
                    .child(
                        Text::label_large(toggle_label)
                            .emphasized(true)
                            .color_override(tokens.primary),
                    ),
            );

            if is_expanded {
                let total_nodes = provider.proxies.len();
                let visible_limit = self.visible_node_limit(&name).min(total_nodes);
                let mut node_list = div().flex().flex_col().gap(px(2.0)).w_full();
                for (node_idx, node_name) in provider.proxies.iter().take(visible_limit).enumerate()
                {
                    let delay = nodes
                        .get(node_name.as_str())
                        .and_then(|node| node.latest_delay_ms);
                    let testing = delay_testing.contains(node_name.as_str());
                    let pos = SegmentedPosition::for_index(node_idx, visible_limit);
                    let (top_r, bot_r) = match pos {
                        SegmentedPosition::First => (px(14.0), px(4.0)),
                        SegmentedPosition::Middle => (px(4.0), px(4.0)),
                        SegmentedPosition::Last => (px(4.0), px(14.0)),
                        SegmentedPosition::Only => (px(14.0), px(14.0)),
                    };
                    let latency_slot: AnyElement = if testing {
                        MorphLoader::new(
                            ("proxy-provider-node-loader", idx * 100_000 + node_idx),
                            rust_i18n::t!("proxies.probe_tooltip", node = node_name.as_str())
                                .into_owned(),
                        )
                        .size(px(16.0))
                        .into_any_element()
                    } else {
                        LatencyBadge::new(delay).into_any_element()
                    };

                    let node_row = div()
                        .id(SharedString::from(format!(
                            "proxy-provider-node-{idx}-{node_idx}"
                        )))
                        .w_full()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded_tl(top_r)
                        .rounded_tr(top_r)
                        .rounded_bl(bot_r)
                        .rounded_br(bot_r)
                        .bg(tokens.surface_container_lowest)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div().flex_1().min_w_0().child(
                                Text::body_medium(node_name.clone())
                                    .truncate_to_container()
                                    .color(ColorRole::OnSurface),
                            ),
                        )
                        .child(latency_slot);
                    #[cfg(any(test, feature = "test-support"))]
                    let node_row = node_row.test_support();
                    node_list = node_list.child(node_row);
                }
                if visible_limit < total_nodes {
                    let remaining = total_nodes - visible_limit;
                    let more_view = cx.weak_entity();
                    let more_name = name.clone();
                    node_list = node_list.child(
                        div().w_full().pt(px(6.0)).flex().justify_center().child(
                            Button::tonal(
                                SharedString::from(format!("proxy-provider-more-{idx}")),
                                rust_i18n::t!(
                                    "proxies.providers.show_more_nodes",
                                    remaining = remaining
                                )
                                .into_owned(),
                            )
                            .size(ControlSize::ExtraSmall)
                            .on_activate(move |_, cx| {
                                let _ = more_view.update(cx, |this, cx| {
                                    this.show_more_provider_nodes(more_name.clone(), cx);
                                });
                            }),
                        ),
                    );
                }
                content = content.child(DisclosureReveal::new(
                    SharedString::from(format!("proxy-provider-nodes-reveal-{name}")),
                    node_list,
                ));
            }
        }

        SegmentedRow::new()
            .id(SharedString::from(format!("proxy-provider-card-{idx}")))
            .expanded(is_expanded)
            .padding_x(px(18.0))
            .padding_y(px(16.0))
            .child(content)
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

        let update_all_view = cx.weak_entity();
        let update_all_label = rust_i18n::t!("proxies.providers.update_all").into_owned();
        let update_all_icon: AnyElement = if self.updating_all {
            MorphLoader::new(
                "proxy-providers-update-all-loader",
                update_all_label.clone(),
            )
            .size(px(16.0))
            .into_any_element()
        } else {
            symbol_icon(Symbol::REFRESH).into_any_element()
        };
        let update_all_btn = Button::tonal("proxy-providers-update-all", update_all_label)
            .size(ControlSize::Small)
            .leading_icon(update_all_icon)
            .disabled(proxies.providers.is_empty() || !runtime.kernel_running || self.updating_all)
            .on_activate(move |_, cx| {
                let _ = update_all_view.update(cx, |this, cx| {
                    this.trigger_update_all(cx);
                });
            });

        let header = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                TonalPill::new(
                    rust_i18n::t!(
                        "proxies.providers.count_summary",
                        count = proxies.providers.len()
                    )
                    .into_owned(),
                )
                .tone(TonalPillTone::Secondary),
            )
            .child(update_all_btn);

        let scroll_content = if proxies.providers.is_empty() {
            SheetBody::new().child(
                EmptyCanvas::new(rust_i18n::t!("proxies.providers.empty").into_owned())
                    .icon(symbol_icon(Symbol::CLOUD_DOWNLOAD).size(px(30.0))),
            )
        } else {
            let rows = proxies.providers.iter().enumerate().map(|(idx, provider)| {
                self.render_provider_row(
                    idx,
                    provider,
                    &proxies.nodes,
                    &proxies.delay_testing,
                    runtime.kernel_running,
                    &delay_url,
                    delay_timeout,
                    &tokens,
                    cx,
                )
            });
            SheetBody::new().child(SegmentedGroup::new().rows(rows))
        };

        div()
            .id("proxy-providers-sheet")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(div().flex_none().w_full().pt(px(4.0)).child(header))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("proxy-providers-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(scroll_content),
                    )
                    .child(Scrollbar::vertical(
                        "proxy-providers-scrollbar",
                        &self.scroll,
                    )),
            )
    }
}
