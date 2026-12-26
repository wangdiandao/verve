//! Concept C ("Editorial Sanctuary") Material 3 Expressive segmented containment profile row
//! renderer with active `primary_container` highlight + filled check badge, masked host pills,
//! animated `WavyQuotaBar` traffic progress, native button loading feedback, and `⋯` overflow menu.

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use gpui_material::{
    Button, ButtonVariant, ControlSize, IconButton, Menu, MenuItem, SemanticTone, Text, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{ProfileEntry, ProfileSource, ProfileUsage};
use verve_core::{ProfilesSlice, SettingsSlice};
use verve_ui_kit::{
    SegmentedRow, ThemeTokens, TonalPill, TonalPillTone, WavyQuotaBar, editorial_menu_style,
    format_bytes, format_unix_date, format_unix_datetime,
};

use crate::shell::nav::{symbol_icon, symbol_icon_filled};

use super::editor_sheet::OverrideWorkbenchTab;
use super::{
    ExpirationStatus, ProfilesView, classify_expiration, compute_quota_fraction,
    format_update_interval, quota_tone, redact_subscription_host,
};

impl ProfilesView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_profile_row(
        &self,
        idx: usize,
        entry: &ProfileEntry,
        profiles: &ProfilesSlice,
        settings: &SettingsSlice,
        now_unix: i64,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> SegmentedRow {
        let is_active = profiles.active_profile_id.as_deref() == Some(entry.id.as_str());
        let is_highlighted = self.highlighted_profile_id.as_deref() == Some(entry.id.as_str());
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

        let remote_interval_mins = match &entry.source {
            ProfileSource::Remote {
                update_interval_mins,
                ..
            } => update_interval_mins.filter(|&mins| mins > 0),
            ProfileSource::Local => None,
        };

        let primary_fg = if is_active {
            tokens.on_primary_container
        } else {
            tokens.on_surface
        };
        let secondary_fg = if is_active {
            tokens.on_primary_container.opacity(0.82)
        } else {
            tokens.on_surface_variant
        };

        // Leading circular check badge (active) or document glyph (inactive).
        let leading_badge = div()
            .flex_none()
            .size(px(32.0))
            .rounded_full()
            .bg(if is_active {
                tokens.primary
            } else {
                tokens.surface_container_highest
            })
            .text_color(if is_active {
                tokens.on_primary
            } else {
                tokens.on_surface_variant
            })
            .flex()
            .items_center()
            .justify_center()
            .child(if is_active {
                symbol_icon_filled(Symbol::CHECK).size(px(18.0))
            } else {
                symbol_icon(Symbol::DESCRIPTION).size(px(18.0))
            });

        // Title + concise tonal metadata pills (source kind, redacted host/file, interval, overrides).
        let mut pills_row = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(TonalPill::new(source_pill).tone(if is_active {
                TonalPillTone::Secondary
            } else {
                TonalPillTone::Primary
            }))
            .child(
                div()
                    .max_w(px(240.0))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(if is_active {
                        tokens.surface_container_lowest.opacity(0.65)
                    } else {
                        tokens.surface_container_high
                    })
                    .overflow_hidden()
                    .child(
                        Text::label_medium(source_label)
                            .truncate(px(220.0))
                            .color_override(primary_fg),
                    ),
            );

        if profiles.paused_subscription_ids.contains(&entry.id) && remote_interval_mins.is_some() {
            pills_row = pills_row.child(
                TonalPill::new(rust_i18n::t!("profiles.history.paused").into_owned())
                    .tone(TonalPillTone::Warning)
                    .leading_icon(symbol_icon(Symbol::PAUSE).size(px(13.0))),
            );
        } else if let Some(mins) = remote_interval_mins {
            pills_row = pills_row.child(
                TonalPill::new(format_update_interval(mins))
                    .tone(TonalPillTone::Neutral)
                    .leading_icon(symbol_icon(Symbol::SCHEDULE).size(px(13.0))),
            );
        }

        if entry.merge_file_name.is_some() {
            pills_row = pills_row.child(
                TonalPill::new(rust_i18n::t!("profiles.badge.merge").into_owned())
                    .tone(TonalPillTone::Secondary),
            );
        }

        if entry.script_file_name.is_some() {
            pills_row = pills_row.child(
                TonalPill::new(rust_i18n::t!("profiles.badge.script").into_owned())
                    .tone(TonalPillTone::Neutral),
            );
        }

        let row_activate_cmd = self.commands.clone();
        let row_activate_id = entry.id.clone();

        let title_block = div()
            .id(("profile-card-header", idx))
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(14.0))
            .child(leading_badge)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div().flex_1().min_w_0().child(
                                    Text::title_medium(entry.name.clone())
                                        .emphasized(true)
                                        .truncate_to_container()
                                        .color_override(primary_fg),
                                ),
                            ),
                    )
                    .child(pills_row),
            );

        // Trailing action cluster: Activate (inactive), Refresh (remote w/ native loading),
        // Overrides workbench, and `⋯` overflow menu.
        let mut actions = div()
            .id(("profile-card-actions", idx))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .on_click(|_, _, cx| {
                cx.stop_propagation();
            });

        if !is_active {
            let activate_cmd = self.commands.clone();
            let activate_id = entry.id.clone();
            actions = actions.child(
                Button::new(
                    ("profile-activate", idx),
                    rust_i18n::t!("profiles.activate_btn").into_owned(),
                )
                .size(ControlSize::ExtraSmall)
                .variant(ButtonVariant::FilledTonal)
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
            let refresh_label = rust_i18n::t!("common.refresh").into_owned();
            let refresh_btn = IconButton::new(
                ("profile-refresh", idx),
                refresh_label.clone(),
                symbol_icon(Symbol::REFRESH),
            )
            .size(ControlSize::ExtraSmall)
            .loading(is_refreshing)
            .on_activate(move |window, cx| {
                let _ = weak_refresh.update(cx, |this, cx| {
                    this.refresh_profile(refresh_id.clone(), refresh_name.clone(), window, cx);
                });
            });
            actions = actions.child(Tooltip::plain(
                ("profile-refresh-tip", idx),
                refresh_btn,
                refresh_label,
            ));
        }

        {
            let weak_workbench = cx.weak_entity();
            let workbench_id = entry.id.clone();
            let overrides_label = rust_i18n::t!("profiles.overrides_btn").into_owned();
            let overrides_btn = IconButton::new(
                ("profile-overrides", idx),
                overrides_label.clone(),
                symbol_icon(Symbol::CODE),
            )
            .size(ControlSize::ExtraSmall)
            .on_activate(move |window, cx| {
                let _ = weak_workbench.update(cx, |this, cx| {
                    this.open_profile_workbench(
                        &workbench_id,
                        OverrideWorkbenchTab::RawYaml,
                        window,
                        cx,
                    );
                });
            });
            actions = actions.child(Tooltip::plain(
                ("profile-overrides-tip", idx),
                overrides_btn,
                overrides_label,
            ));
        }

        let homepage_url = settings
            .syncable
            .profile_web_page_url(&entry.id)
            .map(ToOwned::to_owned);

        let mut overflow_items: Vec<MenuItem> = Vec::new();
        {
            let weak_meta = cx.weak_entity();
            let meta_id = entry.id.clone();
            overflow_items.push(
                MenuItem::new(
                    format!("profile-meta-{idx}"),
                    rust_i18n::t!("profiles.meta_btn").into_owned(),
                )
                .leading(|| symbol_icon(Symbol::EDIT))
                .on_activate(move |window, cx| {
                    let _ = weak_meta.update(cx, |this, cx| {
                        this.open_profile_meta(&meta_id, window, cx);
                    });
                }),
            );
        }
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

        {
            let weak_runtime = cx.weak_entity();
            let runtime_id = entry.id.clone();
            overflow_items.push(
                MenuItem::new(
                    format!("profile-runtime-preview-{idx}"),
                    rust_i18n::t!("profiles.workbench.tab_runtime").into_owned(),
                )
                .leading(|| symbol_icon(Symbol::VISIBILITY))
                .on_activate(move |window, cx| {
                    let _ = weak_runtime.update(cx, |this, cx| {
                        this.open_profile_workbench(
                            &runtime_id,
                            OverrideWorkbenchTab::RuntimePreview,
                            window,
                            cx,
                        );
                    });
                }),
            );
        }

        if is_remote {
            let view = cx.weak_entity();
            let id = entry.id.clone();
            let name = entry.name.clone();
            overflow_items.push(
                MenuItem::new(
                    format!("profile-preview-update-{idx}"),
                    rust_i18n::t!("profiles.preview.action").into_owned(),
                )
                .leading(|| symbol_icon(Symbol::VISIBILITY))
                .on_activate(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.preview_update(id.clone(), name.clone(), window, cx)
                    });
                }),
            );
        }

        if is_remote {
            let view = cx.weak_entity();
            let history_id = entry.id.clone();
            overflow_items.push(
                MenuItem::new(
                    format!("profile-history-{idx}"),
                    rust_i18n::t!("profiles.history.action").into_owned(),
                )
                .leading(|| symbol_icon(Symbol::HISTORY))
                .on_activate(move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.open_subscription_history(&history_id, window, cx);
                    });
                }),
            );
        }

        let settings = &self.store.read(cx).settings().syncable;
        if settings.profile_node_sources.contains_key(&entry.id)
            || (settings.dependents_of(&entry.id).next().is_none()
                && settings.profiles.iter().any(|p| {
                    p.id != entry.id && !settings.profile_node_sources.contains_key(&p.id)
                }))
        {
            let view = cx.weak_entity();
            let base = entry.id.clone();
            overflow_items.push(
                MenuItem::new(
                    format!("profile-sources-{idx}"),
                    rust_i18n::t!("profiles.sources.title").into_owned(),
                )
                .leading(|| symbol_icon(Symbol::ACCOUNT_TREE))
                .on_activate(move |window, cx| {
                    let _ = view.update(cx, |this, cx| this.open_node_sources(&base, window, cx));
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

        let more_label = rust_i18n::t!("profiles.more_actions_btn").into_owned();
        let overflow_menu = Menu::new(
            SharedString::from(format!("profile-more-menu-{idx}")),
            IconButton::new(
                ("profile-more-btn", idx),
                more_label.clone(),
                symbol_icon(Symbol::MORE_HORIZ),
            )
            .size(ControlSize::ExtraSmall),
            overflow_items,
        )
        .accessible_label(more_label.clone())
        .appearance(editorial_menu_style());
        actions = actions.child(Tooltip::plain(
            ("profile-more-tip", idx),
            overflow_menu,
            more_label,
        ));

        let top_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(title_block)
            .child(actions);

        let mut content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(top_row);

        if let Some(u) = usage {
            content = content.child(render_usage_section(
                idx,
                u,
                now_unix,
                is_active,
                primary_fg,
                secondary_fg,
                tokens,
            ));
        }

        if let Some(failure) = refresh_failure {
            content = content.child(
                div()
                    .id(("profile-refresh-failure", idx))
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(14.0))
                    .bg(tokens.error_container)
                    .text_color(tokens.on_error_container)
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_none()
                            .pt(px(1.0))
                            .text_color(tokens.error)
                            .child(symbol_icon_filled(Symbol::WARNING).size(px(16.0))),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Text::label_medium(
                                rust_i18n::t!(
                                    "profiles.refresh_failed_label",
                                    time = format_unix_datetime(failure.failed_at_unix_secs),
                                    count = failure.consecutive_failures,
                                    message = failure.message.as_str()
                                )
                                .into_owned(),
                            )
                            .wrap()
                            .max_lines(3)
                            .color_override(tokens.on_error_container),
                        ),
                    ),
            );
        }

        let row_content = if is_highlighted {
            div()
                .w_full()
                .rounded(px(16.0))
                .border_2()
                .border_color(tokens.primary)
                .bg(tokens.secondary_container.opacity(0.35))
                .p(px(8.0))
                .child(content)
                .into_any_element()
        } else {
            content.into_any_element()
        };

        SegmentedRow::new()
            .id(SharedString::from(format!("profile-card-{}", entry.id)))
            .aria_label(entry.name.clone())
            .selected(is_active)
            .when(!is_active, |row| {
                row.on_click(move |_, _| {
                    row_activate_cmd.activate_profile(row_activate_id.clone());
                })
            })
            .padding_x(px(20.0))
            .padding_y(px(16.0))
            .child(row_content)
    }
}

fn render_usage_section(
    idx: usize,
    usage: &ProfileUsage,
    now_unix: i64,
    is_active: bool,
    primary_fg: gpui::Hsla,
    secondary_fg: gpui::Hsla,
    _tokens: &ThemeTokens,
) -> impl IntoElement {
    let used_bytes = usage.upload_bytes.saturating_add(usage.download_bytes);
    let expiry_status = classify_expiration(usage.expire_unix_secs, now_unix);
    let (expiry_text, expiry_tone) = match (expiry_status, usage.expire_unix_secs) {
        (ExpirationStatus::Never, _) | (_, None) => (
            rust_i18n::t!("common.never").into_owned(),
            TonalPillTone::Neutral,
        ),
        (ExpirationStatus::Expired, Some(expire)) => (
            rust_i18n::t!("profiles.expired_label", date = format_unix_date(expire)).into_owned(),
            TonalPillTone::Error,
        ),
        (ExpirationStatus::ExpiringSoon, Some(expire)) => (
            rust_i18n::t!("profiles.expires_label", date = format_unix_date(expire)).into_owned(),
            TonalPillTone::Warning,
        ),
        (_, Some(expire)) => (
            rust_i18n::t!("profiles.expires_label", date = format_unix_date(expire)).into_owned(),
            if is_active {
                TonalPillTone::Secondary
            } else {
                TonalPillTone::Neutral
            },
        ),
    };

    let updated_text = rust_i18n::t!(
        "profiles.updated_at_label",
        time = format_unix_datetime(usage.updated_at_unix_secs)
    )
    .into_owned();

    let mut left_metrics = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0));

    let determinate_fraction = match (usage.total_bytes, compute_quota_fraction(usage)) {
        (Some(total), Some(fraction)) => {
            let percent = format!("{:.0}%", fraction * 100.0);
            let percent_tone = match quota_tone(fraction) {
                SemanticTone::Danger => TonalPillTone::Error,
                SemanticTone::Warning => TonalPillTone::Warning,
                _ => {
                    if is_active {
                        TonalPillTone::Secondary
                    } else {
                        TonalPillTone::Neutral
                    }
                }
            };
            left_metrics = left_metrics
                .child(
                    Text::label_large(
                        rust_i18n::t!(
                            "profiles.quota_used_total",
                            used = format_bytes(used_bytes),
                            total = format_bytes(total)
                        )
                        .into_owned(),
                    )
                    .emphasized(true)
                    .color_override(primary_fg),
                )
                .child(TonalPill::new(percent).tone(percent_tone));
            Some(fraction)
        }
        _ => {
            left_metrics = left_metrics.child(
                Text::label_large(
                    rust_i18n::t!("profiles.quota_unlimited", used = format_bytes(used_bytes))
                        .into_owned(),
                )
                .emphasized(true)
                .color_override(primary_fg),
            );
            None
        }
    };

    let right_pills = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(TonalPill::new(expiry_text).tone(expiry_tone))
        .child(Text::label_medium(updated_text).color_override(secondary_fg));

    let metrics_row = div()
        .w_full()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(left_metrics)
        .child(right_pills);

    div()
        .w_full()
        .pl(px(46.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(metrics_row)
        .when_some(determinate_fraction, |col, fraction| {
            col.child(
                WavyQuotaBar::new(
                    ("profile-quota-progress", idx),
                    rust_i18n::t!("profiles.quota_label").into_owned(),
                )
                .value(fraction)
                .tone(quota_tone(fraction))
                .animate_wave(is_active),
            )
        })
}
