//! Profile registry card renderer with redacted subscription hostnames, concise quota/expiry
//! rows, and a clean `⋯` overflow menu for secondary actions.

use gpui::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use gpui_material::{
    Button, ButtonVariant, ControlSize, IconButton, LinearProgress, Menu, MenuItem, SemanticTone,
};
use gpui_material_symbols::Symbol;
use verve_core::ProfilesSlice;
use verve_core::config::{ProfileEntry, ProfileSource, ProfileUsage};
use verve_ui_kit::{
    HealthIndicator, KernelHealthState, ThemeTokens, format_bytes, format_unix_date,
    format_unix_datetime,
};

use crate::shell::nav::symbol_icon;

use super::editor_sheet::OverrideWorkbenchTab;
use super::{
    ExpirationStatus, ProfilesView, classify_expiration, compute_quota_fraction,
    format_update_interval, quota_tone, redact_subscription_host,
};

impl ProfilesView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_profile_card(
        &self,
        idx: usize,
        entry: &ProfileEntry,
        profiles: &ProfilesSlice,
        now_unix: i64,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_active = profiles.active_profile_id.as_deref() == Some(entry.id.as_str());
        let is_remote = matches!(entry.source, ProfileSource::Remote { .. });
        let usage = profiles.usages.get(&entry.id);
        let refresh_failure = profiles.refresh_failures.get(&entry.id);
        let total_profiles = profiles.profiles.len();

        let (source_pill, source_label) = match &entry.source {
            ProfileSource::Local => (
                rust_i18n::t!("profiles.source_local_pill").into_owned(),
                entry.file_name.clone(),
            ),
            ProfileSource::Remote { url, .. } => (
                rust_i18n::t!("profiles.source_remote_pill").into_owned(),
                redact_subscription_host(url),
            ),
        };

        let active_label = rust_i18n::t!("profiles.status.active").into_owned();
        let header_activate_cmd = self.commands.clone();
        let header_activate_id = entry.id.clone();

        let remote_interval_mins = match &entry.source {
            ProfileSource::Remote {
                update_interval_mins,
                ..
            } => update_interval_mins.filter(|&mins| mins > 0),
            ProfileSource::Local => None,
        };

        let mut title_row = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tokens.on_surface)
                    .child(entry.name.clone()),
            );

        if let Some(mins) = remote_interval_mins {
            title_row = title_row.child(
                div()
                    .flex_none()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded_full()
                    .bg(tokens.surface_container_high)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.on_surface_variant)
                    .child(format_update_interval(mins)),
            );
        }

        if entry.merge_file_name.is_some() {
            title_row = title_row.child(
                div()
                    .flex_none()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded_full()
                    .bg(tokens.secondary_container)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.on_secondary_container)
                    .child(rust_i18n::t!("profiles.badge.merge").into_owned()),
            );
        }

        if entry.script_file_name.is_some() {
            title_row = title_row.child(
                div()
                    .flex_none()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded_full()
                    .bg(tokens.tertiary_container)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.on_tertiary_container)
                    .child(rust_i18n::t!("profiles.badge.script").into_owned()),
            );
        }

        let source_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .min_w_0()
            .child(
                div()
                    .flex_none()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(6.0))
                    .bg(tokens.surface_container_high)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.on_surface_variant)
                    .child(source_pill),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(tokens.on_surface_variant)
                    .child(source_label),
            );

        let header =
            div()
                .id(("profile-card-header", idx))
                .w_full()
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .gap(px(10.0))
                .when(!is_active, |el| {
                    el.cursor_pointer().on_click(move |_, _, _| {
                        header_activate_cmd.activate_profile(header_activate_id.clone());
                    })
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(title_row)
                        .child(source_row),
                )
                .when(is_active, |row| {
                    row.child(div().flex_none().child(
                        HealthIndicator::new(KernelHealthState::Running).label(active_label),
                    ))
                });

        let mut left_actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));

        if !is_active {
            let activate_cmd = self.commands.clone();
            let activate_id = entry.id.clone();
            left_actions = left_actions.child(
                Button::new(
                    ("profile-activate", idx),
                    rust_i18n::t!("profiles.activate_btn").into_owned(),
                )
                .size(ControlSize::ExtraSmall)
                .variant(ButtonVariant::Filled)
                .on_activate(move |_, _| {
                    activate_cmd.activate_profile(activate_id.clone());
                }),
            );
        }

        if is_remote {
            let is_refreshing = self.is_profile_refreshing_in_slice(&entry.id, profiles);
            let weak_refresh = cx.weak_entity();
            let refresh_id = entry.id.clone();
            let refresh_name = entry.name.clone();
            left_actions = left_actions.child(
                Button::new(
                    ("profile-refresh", idx),
                    rust_i18n::t!("common.refresh").into_owned(),
                )
                .size(ControlSize::ExtraSmall)
                .variant(ButtonVariant::Outlined)
                .leading_icon(symbol_icon(Symbol::REFRESH))
                .loading(is_refreshing)
                .on_activate(move |window, cx| {
                    let _ = weak_refresh.update(cx, |this, cx| {
                        this.refresh_profile(refresh_id.clone(), refresh_name.clone(), window, cx);
                    });
                }),
            );
        }

        let weak_workbench = cx.weak_entity();
        let workbench_id = entry.id.clone();
        left_actions = left_actions.child(
            Button::new(
                ("profile-overrides", idx),
                rust_i18n::t!("profiles.overrides_btn").into_owned(),
            )
            .size(ControlSize::ExtraSmall)
            .variant(ButtonVariant::Outlined)
            .leading_icon(symbol_icon(Symbol::CODE))
            .on_activate(move |window, cx| {
                let _ = weak_workbench.update(cx, |this, cx| {
                    this.open_profile_workbench(
                        &workbench_id,
                        OverrideWorkbenchTab::RawYaml,
                        window,
                        cx,
                    );
                });
            }),
        );

        let weak_meta = cx.weak_entity();
        let meta_id = entry.id.clone();
        let edit_btn = IconButton::new(
            ("profile-meta", idx),
            rust_i18n::t!("profiles.meta_btn").into_owned(),
            symbol_icon(Symbol::EDIT),
        )
        .size(ControlSize::ExtraSmall)
        .on_activate(move |window, cx| {
            let _ = weak_meta.update(cx, |this, cx| {
                this.open_profile_meta(&meta_id, window, cx);
            });
        });

        let homepage_url = self
            .store
            .read(cx)
            .settings()
            .syncable
            .profile_web_page_url(&entry.id)
            .map(ToOwned::to_owned);

        let mut overflow_items: Vec<MenuItem> = Vec::new();
        {
            let weak_detail = cx.weak_entity();
            let detail_id = entry.id.clone();
            overflow_items.push(
                MenuItem::new(
                    format!("profile-details-{idx}"),
                    rust_i18n::t!("profiles.details_btn").into_owned(),
                )
                .leading(|| symbol_icon(Symbol::INFO))
                .on_activate(move |window, cx| {
                    let _ = weak_detail.update(cx, |this, cx| {
                        this.open_profile_detail(&detail_id, window, cx);
                    });
                }),
            );
        }

        if let Some(url) = homepage_url {
            let homepage_cmds = self.commands.clone();
            overflow_items.push(
                MenuItem::new(
                    format!("profile-open-homepage-{idx}"),
                    rust_i18n::t!("profiles.open_homepage_btn").into_owned(),
                )
                .leading(|| symbol_icon(Symbol::PUBLIC))
                .on_activate(move |_, _| {
                    if let Err(err) = crate::shell::os_open::open_url(&url) {
                        homepage_cmds.notify_error(
                            rust_i18n::t!("profiles.open_homepage_error", error = err).into_owned(),
                        );
                    }
                }),
            );
        }

        if is_remote {
            let weak_copy = cx.weak_entity();
            let copy_id = entry.id.clone();
            overflow_items.push(
                MenuItem::new(
                    format!("profile-copy-url-{idx}"),
                    rust_i18n::t!("profiles.copy_url_btn").into_owned(),
                )
                .leading(|| symbol_icon(Symbol::CONTENT_COPY))
                .on_activate(move |_, cx| {
                    let _ = weak_copy.update(cx, |this, cx| {
                        this.copy_profile_url(&copy_id, cx);
                    });
                }),
            );
        }

        {
            let weak_external = cx.weak_entity();
            let external_id = entry.id.clone();
            overflow_items.push(
                MenuItem::new(
                    format!("profile-open-external-{idx}"),
                    rust_i18n::t!("profiles.open_external_btn").into_owned(),
                )
                .leading(|| symbol_icon(Symbol::OPEN_IN_NEW))
                .on_activate(move |window, cx| {
                    let _ = weak_external.update(cx, |this, cx| {
                        this.open_profile_externally(&external_id, window, cx);
                    });
                }),
            );
        }

        if total_profiles > 1 {
            if idx > 0 {
                let weak_up = cx.weak_entity();
                overflow_items.push(
                    MenuItem::new(
                        format!("profile-move-up-{idx}"),
                        rust_i18n::t!("profiles.move_up_btn").into_owned(),
                    )
                    .leading(|| symbol_icon(Symbol::ARROW_UPWARD))
                    .on_activate(move |_, cx| {
                        let _ = weak_up.update(cx, |this, cx| {
                            this.move_profile(idx, -1, cx);
                        });
                    }),
                );
            }
            if idx + 1 < total_profiles {
                let weak_down = cx.weak_entity();
                overflow_items.push(
                    MenuItem::new(
                        format!("profile-move-down-{idx}"),
                        rust_i18n::t!("profiles.move_down_btn").into_owned(),
                    )
                    .leading(|| symbol_icon(Symbol::ARROW_DOWNWARD))
                    .on_activate(move |_, cx| {
                        let _ = weak_down.update(cx, |this, cx| {
                            this.move_profile(idx, 1, cx);
                        });
                    }),
                );
            }
        }

        {
            let weak_delete = cx.weak_entity();
            let delete_id = entry.id.clone();
            overflow_items.push(
                MenuItem::new(
                    format!("profile-delete-{idx}"),
                    rust_i18n::t!("profiles.delete_btn").into_owned(),
                )
                .tone(SemanticTone::Danger)
                .leading(|| symbol_icon(Symbol::DELETE))
                .on_activate(move |window, cx| {
                    let _ = weak_delete.update(cx, |this, cx| {
                        this.open_delete_confirm(&delete_id, window, cx);
                    });
                }),
            );
        }

        let overflow_menu = Menu::new(
            SharedString::from(format!("profile-more-menu-{idx}")),
            IconButton::new(
                ("profile-more-btn", idx),
                rust_i18n::t!("profiles.more_actions_btn").into_owned(),
                symbol_icon(Symbol::MORE_HORIZ),
            )
            .size(ControlSize::ExtraSmall),
            overflow_items,
        );

        let right_actions = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .child(edit_btn)
            .child(overflow_menu);

        let actions = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(left_actions)
            .child(right_actions);

        let mut card = div()
            .id(("profile-card", idx))
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .justify_between()
            .gap(px(10.0))
            .p(px(14.0))
            .rounded(px(16.0))
            .bg(if is_active {
                tokens.surface_container
            } else {
                tokens.surface_container_low
            })
            .border_1()
            .border_color(if is_active {
                tokens.primary
            } else {
                tokens.outline_variant
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(header)
                    .when_some(usage, |col, u| {
                        col.child(render_usage_section(idx, u, now_unix, tokens))
                    })
                    .when_some(refresh_failure, |col, failure| {
                        col.child(
                            div()
                                .id(("profile-refresh-failure", idx))
                                .w_full()
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .bg(tokens.error_container)
                                .text_xs()
                                .text_color(tokens.on_error_container)
                                .line_clamp(3)
                                .child(
                                    rust_i18n::t!(
                                        "profiles.refresh_failed_label",
                                        time = format_unix_datetime(failure.failed_at_unix_secs),
                                        count = failure.consecutive_failures,
                                        message = failure.message.as_str()
                                    )
                                    .into_owned(),
                                ),
                        )
                    }),
            );

        card = card.child(actions);
        card
    }
}

fn render_usage_section(
    idx: usize,
    usage: &ProfileUsage,
    now_unix: i64,
    tokens: &ThemeTokens,
) -> impl IntoElement {
    let used_bytes = usage.upload_bytes.saturating_add(usage.download_bytes);
    let mut section = div().w_full().flex().flex_col().gap(px(6.0));

    if let (Some(total), Some(fraction)) = (usage.total_bytes, compute_quota_fraction(usage)) {
        let percent = format!("{:.0}%", fraction * 100.0);
        section = section
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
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
                                    "profiles.quota_used_total",
                                    used = format_bytes(used_bytes),
                                    total = format_bytes(total)
                                )
                                .into_owned(),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_surface_variant)
                            .child(percent),
                    ),
            )
            .child(
                LinearProgress::new(
                    ("profile-quota-progress", idx),
                    rust_i18n::t!("profiles.quota_label").into_owned(),
                )
                .value(fraction)
                .tone(quota_tone(fraction)),
            );
    } else {
        section = section.child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens.on_surface_variant)
                .child(
                    rust_i18n::t!("profiles.quota_unlimited", used = format_bytes(used_bytes))
                        .into_owned(),
                ),
        );
    }

    let expiry_status = classify_expiration(usage.expire_unix_secs, now_unix);
    let (expiry_text, expiry_color, expiry_weight) = match (expiry_status, usage.expire_unix_secs) {
        (ExpirationStatus::Never, _) => (
            rust_i18n::t!("common.never").into_owned(),
            tokens.on_surface_variant,
            FontWeight::NORMAL,
        ),
        (ExpirationStatus::Expired, Some(expire)) => (
            rust_i18n::t!("profiles.expired_label", date = format_unix_date(expire)).into_owned(),
            tokens.error,
            FontWeight::MEDIUM,
        ),
        (ExpirationStatus::ExpiringSoon, Some(expire)) => (
            rust_i18n::t!("profiles.expires_label", date = format_unix_date(expire)).into_owned(),
            tokens.tertiary,
            FontWeight::MEDIUM,
        ),
        (_, Some(expire)) => (
            rust_i18n::t!("profiles.expires_label", date = format_unix_date(expire)).into_owned(),
            tokens.on_surface_variant,
            FontWeight::NORMAL,
        ),
        (_, None) => (
            rust_i18n::t!("common.never").into_owned(),
            tokens.on_surface_variant,
            FontWeight::NORMAL,
        ),
    };

    let updated_text = rust_i18n::t!(
        "profiles.updated_at_label",
        time = format_unix_datetime(usage.updated_at_unix_secs)
    )
    .into_owned();

    section.child(
        div()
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
                    .font_weight(expiry_weight)
                    .text_color(expiry_color)
                    .child(expiry_text),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(tokens.on_surface_variant)
                    .child(updated_text),
            ),
    )
}
