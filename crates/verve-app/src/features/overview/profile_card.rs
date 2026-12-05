//! Overview right column card: active profile quick-switch, quota progress, and primary
//! outbound selector.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Context, ElementId, FontWeight, ParentElement, SharedString, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use gpui_material::{
    Button, ButtonVariant, ControlSize, Divider, DropdownAnchor, DropdownOption, ExposedDropdown,
    IconButton, LinearProgress, SemanticTone,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{DEFAULT_DELAY_TEST_URL, ProfileSource};
use verve_core::kernel::{ProxyGroupKind, ProxyMode};
use verve_ui_kit::{EmptyState, LatencyBadge, SectionCard, format_bytes, theme_tokens};

use crate::features::profile_metrics::{
    ProfileExpiryStatus, compute_quota_summary, resolve_profile_expiry,
};
use crate::shell::nav::{RouteId, symbol_icon};

use super::{DEFAULT_DELAY_TIMEOUT, OverviewSnapshot, OverviewView, select_primary_proxy_group};

impl OverviewView {
    pub(super) fn render_profile_outbound_card(
        &mut self,
        snapshot: &OverviewSnapshot<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SectionCard {
        let runtime = snapshot.runtime;
        let profiles = snapshot.profiles;
        let proxies = snapshot.proxies;
        let settings = snapshot.settings;
        let now_unix_secs = snapshot.now_unix_secs;
        let tokens = theme_tokens(cx);
        let manage_shell = self.shell.clone();
        let active_id = runtime
            .active_profile_id
            .as_ref()
            .or(profiles.active_profile_id.as_ref());
        let active_entry =
            active_id.and_then(|id| profiles.profiles.iter().find(|entry| &entry.id == id));

        let mut card = SectionCard::new()
            .title(rust_i18n::t!("overview.profile_card.title").into_owned())
            .full_height()
            .header_trailing(
                Button::new(
                    "overview-open-profiles",
                    rust_i18n::t!("overview.profile_card.manage").into_owned(),
                )
                .size(ControlSize::ExtraSmall)
                .variant(ButtonVariant::Text)
                .on_activate(move |window, cx| {
                    manage_shell.navigate(RouteId::Profiles, window, cx);
                }),
            );

        if profiles.profiles.is_empty() {
            let empty_shell = self.shell.clone();
            card = card.child(
                EmptyState::new(
                    rust_i18n::t!("overview.profile_card.empty_title").into_owned(),
                    "",
                )
                .borderless()
                .action(
                    Button::new(
                        "overview-go-profiles",
                        rust_i18n::t!("overview.profile_card.open_profiles").into_owned(),
                    )
                    .size(ControlSize::Small)
                    .variant(ButtonVariant::FilledTonal)
                    .on_activate(move |window, cx| {
                        empty_shell.navigate(RouteId::Profiles, window, cx);
                    }),
                ),
            );
        } else {
            let current_profile_label = active_entry
                .map(|entry| entry.name.clone())
                .or_else(|| runtime.active_profile_name.clone())
                .unwrap_or_else(|| {
                    rust_i18n::t!("overview.profile_card.select_placeholder").into_owned()
                });

            let mut profile_id_map = HashMap::with_capacity(profiles.profiles.len());
            let mut profile_options = Vec::with_capacity(profiles.profiles.len());
            for entry in &profiles.profiles {
                let opt_id = ElementId::Name(SharedString::from(format!(
                    "overview-profile-opt-{}",
                    entry.id
                )));
                profile_id_map.insert(opt_id.clone(), entry.id.clone());
                profile_options.push(DropdownOption::new(opt_id, entry.name.clone()));
            }
            let profile_id_map = Rc::new(profile_id_map);
            let dropdown_state = self.ensure_profile_dropdown(&current_profile_label, window, cx);
            let activate_commands = self.commands.clone();
            let profile_dropdown = ExposedDropdown::new(
                "overview-profile-switcher",
                rust_i18n::t!("overview.profile_card.selector_label").into_owned(),
                &dropdown_state,
                profile_options,
            )
            .primary_anchor(DropdownAnchor::PrimaryNotEditable)
            .on_select(move |option, _, _| {
                if let Some(id) = profile_id_map.get(&option.id) {
                    activate_commands.activate_profile(id.clone());
                }
            });

            let remote_refresh_btn = active_entry.and_then(|entry| {
                matches!(entry.source, ProfileSource::Remote { .. }).then(|| {
                    let is_refreshing = self.is_profile_refreshing_in_slice(&entry.id, profiles);
                    let weak_refresh = cx.weak_entity();
                    let refresh_id = entry.id.clone();
                    let label = if is_refreshing {
                        rust_i18n::t!("overview.profile_card.refreshing_tooltip").into_owned()
                    } else {
                        rust_i18n::t!("overview.profile_card.refresh_tooltip").into_owned()
                    };
                    IconButton::tonal(
                        "overview-profile-refresh",
                        label,
                        symbol_icon(Symbol::REFRESH),
                    )
                    .size(ControlSize::Small)
                    .loading(is_refreshing)
                    .on_activate(move |window, cx| {
                        let _ = weak_refresh.update(cx, |this, cx| {
                            this.refresh_profile(refresh_id.clone(), window, cx);
                        });
                    })
                })
            });

            card = card.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().flex_1().min_w_0().child(profile_dropdown))
                    .when_some(remote_refresh_btn, |row, btn| row.child(btn)),
            );

            if let Some(active_profile_id) = active_id
                && let Some(usage) = profiles.usages.get(active_profile_id)
            {
                let quota = compute_quota_summary(usage);
                let expiry = resolve_profile_expiry(usage.expire_unix_secs, now_unix_secs);

                let quota_label = match (quota.total_bytes, quota.percent) {
                    (Some(total), Some(percent)) if total > 0 => rust_i18n::t!(
                        "overview.profile_card.quota_used_total",
                        used = format_bytes(quota.used_bytes),
                        total = format_bytes(total),
                        percent = percent
                    )
                    .into_owned(),
                    _ => rust_i18n::t!(
                        "overview.profile_card.usage",
                        down = format_bytes(usage.download_bytes),
                        up = format_bytes(usage.upload_bytes)
                    )
                    .into_owned(),
                };

                let (expiry_label, expiry_color) = match expiry {
                    ProfileExpiryStatus::Never => (
                        rust_i18n::t!("common.never").into_owned(),
                        tokens.on_surface_variant,
                    ),
                    ProfileExpiryStatus::Valid(date) => (
                        rust_i18n::t!("overview.profile_card.expires_on", date = date).into_owned(),
                        tokens.on_surface_variant,
                    ),
                    ProfileExpiryStatus::Expired(date) => (
                        format!("{} · {date}", rust_i18n::t!("common.expired")),
                        tokens.error,
                    ),
                };

                let progress_tone = match quota.progress {
                    Some(p) if p >= 0.9 => SemanticTone::Danger,
                    Some(p) if p >= 0.75 => SemanticTone::Warning,
                    _ => SemanticTone::Default,
                };

                card = card.child(
                    div()
                        .w_full()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(10.0))
                        .bg(tokens.surface_container)
                        .border_1()
                        .border_color(tokens.outline_variant)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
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
                                        .child(quota_label),
                                )
                                .child(
                                    div().text_xs().text_color(expiry_color).child(expiry_label),
                                ),
                        )
                        .when_some(quota.progress, |block, progress| {
                            block.child(
                                LinearProgress::new(
                                    "overview-profile-quota-progress",
                                    rust_i18n::t!("overview.profile_card.quota_progress_label")
                                        .into_owned(),
                                )
                                .value(progress)
                                .tone(progress_tone),
                            )
                        }),
                );
            }
        }

        // Primary Proxy Group Outbound Quick-Switch section.
        let proxies_shell = self.shell.clone();
        let primary_group = select_primary_proxy_group(&proxies.groups, runtime.proxy_mode);

        let outbound_header = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .min_w_0()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tokens.on_surface)
                            .child(rust_i18n::t!("overview.outbound.title").into_owned()),
                    )
                    .when_some(primary_group, |row, group| {
                        row.child(
                            div()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded_full()
                                .bg(tokens.secondary_container)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(tokens.on_secondary_container)
                                .child(group.name.clone()),
                        )
                    }),
            )
            .child(
                Button::new(
                    "overview-open-proxies",
                    rust_i18n::t!("overview.outbound.all_proxies").into_owned(),
                )
                .size(ControlSize::ExtraSmall)
                .variant(ButtonVariant::Text)
                .on_activate(move |window, cx| {
                    proxies_shell.navigate(RouteId::Proxies, window, cx);
                }),
            );

        let outbound_body = if runtime.proxy_mode == ProxyMode::Direct {
            div()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(10.0))
                .bg(tokens.surface_container)
                .border_1()
                .border_color(tokens.outline_variant)
                .text_xs()
                .text_color(tokens.on_surface_variant)
                .child(rust_i18n::t!("overview.outbound.direct_mode").into_owned())
        } else if let Some(group) = primary_group {
            let group_name = group.name.clone();
            let current_now = group.now.clone();
            let current_display = current_now.clone().unwrap_or_else(|| "--".to_owned());
            let current_delay = current_now
                .as_ref()
                .and_then(|node| proxies.nodes.get(node))
                .and_then(|meta| meta.latest_delay_ms);

            let current_testing = current_now
                .as_ref()
                .is_some_and(|node| proxies.delay_testing.contains(node));

            let default_delay_url = settings.syncable.default_delay_test_url.trim();
            let delay_url = group
                .effective_test_url(if default_delay_url.is_empty() {
                    DEFAULT_DELAY_TEST_URL
                } else {
                    default_delay_url
                })
                .to_owned();
            let delay_timeout = if settings.syncable.default_delay_test_timeout_ms > 0 {
                Duration::from_millis(settings.syncable.default_delay_test_timeout_ms)
            } else {
                DEFAULT_DELAY_TIMEOUT
            };

            let probe_commands = self.commands.clone();
            let probe_target = current_now.clone();
            let probe_tooltip = rust_i18n::t!(
                "overview.outbound.probe_tooltip",
                node = current_display.as_str()
            )
            .into_owned();
            let probe_btn = IconButton::tonal(
                "overview-outbound-probe",
                probe_tooltip,
                symbol_icon(Symbol::SPEED),
            )
            .size(ControlSize::Small)
            .disabled(probe_target.is_none() || !runtime.kernel_running || current_testing)
            .on_activate(move |_, _| {
                if let Some(node) = probe_target.as_ref() {
                    probe_commands.test_delay(node.clone(), delay_url.clone(), delay_timeout);
                }
            });

            let mut node_name_map = HashMap::with_capacity(group.all.len());
            let mut node_delay_map = HashMap::with_capacity(group.all.len());
            let mut node_options = Vec::with_capacity(group.all.len());
            for (idx, member) in group.all.iter().enumerate() {
                let opt_id =
                    ElementId::Name(SharedString::from(format!("overview-outbound-opt-{idx}")));
                let delay = proxies.nodes.get(member).and_then(|n| n.latest_delay_ms);
                node_name_map.insert(opt_id.clone(), member.clone());
                node_delay_map.insert(opt_id.clone(), delay);
                node_options.push(DropdownOption::new(opt_id, member.clone()));
            }
            let node_name_map = Rc::new(node_name_map);
            let node_delay_map = Rc::new(node_delay_map);

            let outbound_dropdown_state =
                self.ensure_outbound_dropdown(&current_display, window, cx);
            let select_commands = self.commands.clone();
            let select_group = group_name;
            let can_select = runtime.kernel_running
                && group.kind == ProxyGroupKind::Select
                && !group.all.is_empty();

            let outbound_dropdown = ExposedDropdown::new(
                "overview-outbound-switcher",
                rust_i18n::t!("overview.outbound.selector_label").into_owned(),
                &outbound_dropdown_state,
                node_options,
            )
            .primary_anchor(DropdownAnchor::PrimaryNotEditable)
            .disabled(!can_select)
            .option_content(move |option, _, _, _| {
                let delay = node_delay_map.get(&option.id).copied().flatten();
                div()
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
                            .truncate()
                            .text_sm()
                            .child(option.label.clone()),
                    )
                    .child(LatencyBadge::new(delay))
            })
            .on_select(move |option, _, _| {
                if let Some(node) = node_name_map.get(&option.id) {
                    select_commands.select_proxy(select_group.clone(), node.clone());
                }
            });

            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(div().flex_1().min_w_0().child(outbound_dropdown))
                .child(LatencyBadge::new(current_delay).testing(current_testing))
                .child(probe_btn)
        } else if runtime.kernel_running {
            div()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(10.0))
                .bg(tokens.surface_container)
                .border_1()
                .border_color(tokens.outline_variant)
                .text_xs()
                .text_color(tokens.on_surface_variant)
                .child(rust_i18n::t!("overview.outbound.empty_running").into_owned())
        } else {
            let start_cmd = self.commands.clone();
            div()
                .w_full()
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(10.0))
                .bg(tokens.surface_container)
                .border_1()
                .border_color(tokens.outline_variant)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(tokens.on_surface_variant)
                        .child(rust_i18n::t!("overview.outbound.empty_running").into_owned()),
                )
                .child(
                    Button::new(
                        "overview-outbound-start-kernel",
                        rust_i18n::t!("overview.start_kernel").into_owned(),
                    )
                    .size(ControlSize::ExtraSmall)
                    .variant(ButtonVariant::FilledTonal)
                    .leading_icon(symbol_icon(Symbol::PLAY_ARROW))
                    .on_activate(move |_, _| start_cmd.start_kernel()),
                )
        };

        card.child(Divider::horizontal())
            .child(outbound_header)
            .child(outbound_body)
    }
}
