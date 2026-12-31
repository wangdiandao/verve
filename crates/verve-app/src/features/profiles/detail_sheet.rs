//! Scoped detail sheet for inspecting a registered profile's metadata and usage,
//! styled with Concept C ("Editorial Sanctuary") `SegmentedGroup` / `SegmentedRow` containment
//! and animated `WavyQuotaBar` progress.

use gpui::{
    ClipboardItem, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, Role,
    StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use gpui_material::theme::ColorRole;
use gpui_material::{ControlSize, IconButton, Switch, Text, Tooltip};
use gpui_material_symbols::Symbol;
use verve_core::config::{ProfileEntry, ProfileSource};
use verve_core::{DomainKind, FetchDiagnostics, FetchRoute};
use verve_ui_kit::{
    SegmentedGroup, SegmentedRow, SheetBody, TonalPill, TonalPillTone, WavyQuotaBar, format_bytes,
    format_unix_date, format_unix_datetime, theme_tokens,
};

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::features::profile_metrics::current_unix_secs;
use crate::shell::nav::symbol_icon;

use super::{
    ExpirationStatus, classify_expiration, compute_quota_fraction, quota_tone,
    redact_subscription_url,
};

pub(super) struct ProfileDetailSheet {
    profile_id: String,
    shell: crate::shell::ShellHandle,
    fallback_entry: ProfileEntry,
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    inbounds: Option<verve_core::InboundReview>,
    updating_inbounds: bool,
    review_generation: u64,
    _store_sub: Subscription,
}

impl ProfileDetailSheet {
    pub(super) fn new(
        entry: ProfileEntry,
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: crate::shell::ShellHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_sub = cx.subscribe(&store, |this, _, ev: &DomainChanged, cx| {
            if matches!(ev.0, DomainKind::Profiles) {
                if !this.updating_inbounds {
                    this.load_inbounds(cx);
                }
                cx.notify();
            }
        });
        let mut sheet = Self {
            profile_id: entry.id.clone(),
            shell,
            fallback_entry: entry,
            store,
            commands,
            inbounds: None,
            updating_inbounds: false,
            review_generation: 0,
            _store_sub: store_sub,
        };
        sheet.load_inbounds(cx);
        sheet
    }

    fn load_inbounds(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.fallback_entry.source, ProfileSource::Remote { .. }) {
            return;
        }
        self.review_generation = self.review_generation.wrapping_add(1);
        let generation = self.review_generation;
        let id = self.profile_id.clone();
        let commands = self.commands.clone();
        cx.spawn(async move |this, cx| {
            let result = commands.review_inbounds(id).await;
            let _ = this.update(cx, |sheet, cx| {
                if sheet.review_generation != generation {
                    return;
                }
                sheet.inbounds = match result {
                    Ok(review) => review,
                    Err(err) => {
                        commands.notify_core_error(&err);
                        None
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_inbounds(&mut self, allow: bool, cx: &mut Context<Self>) {
        let Some(review) = self.inbounds.clone() else {
            return;
        };
        if self.updating_inbounds || review.allowed == allow {
            return;
        }
        self.updating_inbounds = true;
        self.review_generation = self.review_generation.wrapping_add(1);
        cx.notify();
        let commands = self.commands.clone();
        cx.spawn(async move |this, cx| {
            let result = commands.set_inbound_grant(review, allow).await;
            if let Err(err) = &result {
                commands.notify_core_error(err);
            }
            let _ = this.update(cx, |sheet, cx| {
                sheet.updating_inbounds = false;
                match result {
                    Ok(current) => sheet.inbounds = Some(current),
                    Err(_) => sheet.load_inbounds(cx),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn detail_row(label: String, value: impl IntoElement) -> SegmentedRow {
    SegmentedRow::new()
        .padding_x(px(16.0))
        .padding_y(px(12.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(Text::label_medium(label).color(ColorRole::OnSurfaceVariant))
                .child(div().min_w_0().w_full().child(value)),
        )
}

fn fetch_route_label(route: FetchRoute) -> String {
    match route {
        FetchRoute::Direct => rust_i18n::t!("profiles.sheet.fetch_route_direct").into_owned(),
        FetchRoute::KernelProxy => {
            rust_i18n::t!("profiles.sheet.fetch_route_kernel_proxy").into_owned()
        }
        FetchRoute::SystemProxy => {
            rust_i18n::t!("profiles.sheet.fetch_route_system_proxy").into_owned()
        }
    }
}

fn format_fetch_diagnostics_tooltip(diag: &FetchDiagnostics) -> String {
    let mut lines: Vec<String> = diag
        .attempts
        .iter()
        .map(|attempt| {
            let route = fetch_route_label(attempt.route);
            if attempt.succeeded {
                rust_i18n::t!(
                    "profiles.sheet.fetch_attempt_ok",
                    route = route,
                    ms = attempt.duration_ms
                )
                .into_owned()
            } else {
                let err = attempt.error.as_deref().unwrap_or("-");
                rust_i18n::t!(
                    "profiles.sheet.fetch_attempt_failed",
                    route = route,
                    ms = attempt.duration_ms,
                    error = err
                )
                .into_owned()
            }
        })
        .collect();
    if diag.redirect_hops > 0 {
        lines.push(
            rust_i18n::t!(
                "profiles.sheet.fetch_redirects_note",
                hops = diag.redirect_hops
            )
            .into_owned(),
        );
    }
    if lines.is_empty() {
        rust_i18n::t!(
            "profiles.sheet.fetch_duration_ms",
            ms = diag.total_duration_ms
        )
        .into_owned()
    } else {
        lines.join("\n")
    }
}

impl Render for ProfileDetailSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let now_unix = current_unix_secs();

        let (entry, usage, active, fetch_diag) = {
            let profiles = self.store.read(cx).profiles();
            let entry = profiles
                .profiles
                .iter()
                .find(|p| p.id == self.profile_id)
                .cloned()
                .unwrap_or_else(|| self.fallback_entry.clone());
            let usage = profiles.usages.get(&entry.id).cloned();
            let active = profiles.active_profile_id.as_deref() == Some(entry.id.as_str());
            let fetch_diag = profiles.last_fetch_diagnostics.get(&entry.id).cloned();
            (entry, usage, active, fetch_diag)
        };

        let (source_label, raw_remote_url, accept_invalid_certs) = match &entry.source {
            ProfileSource::Local => (
                rust_i18n::t!("profiles.sheet.source_local").into_owned(),
                None,
                false,
            ),
            ProfileSource::Remote {
                url,
                update_interval_mins,
                accept_invalid_certs,
                ..
            } => {
                let redacted_url = redact_subscription_url(url);
                let label = match update_interval_mins.filter(|&m| m > 0) {
                    Some(mins) => rust_i18n::t!(
                        "profiles.sheet.source_remote",
                        url = redacted_url,
                        mins = mins
                    )
                    .into_owned(),
                    None => {
                        rust_i18n::t!("profiles.sheet.source_remote_manual", url = redacted_url)
                            .into_owned()
                    }
                };
                (label, Some(url.clone()), *accept_invalid_certs)
            }
        };

        let none_label = rust_i18n::t!("common.none").into_owned();
        let status_pill = if active {
            TonalPill::new(rust_i18n::t!("profiles.status.active").into_owned())
                .tone(TonalPillTone::Success)
                .leading_dot(true)
        } else {
            TonalPill::new(rust_i18n::t!("profiles.status.inactive").into_owned())
                .tone(TonalPillTone::Neutral)
        };

        let source_value = if let Some(remote_url) = raw_remote_url {
            let copy_cmds = self.commands.clone();
            let copy_label = rust_i18n::t!("profiles.copy_url_btn").into_owned();
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div().flex_1().min_w_0().child(
                        Text::body_medium(source_label)
                            .wrap()
                            .max_lines(2)
                            .color(ColorRole::OnSurface),
                    ),
                )
                .child(super::qr::share_button(
                    self.shell.clone(),
                    self.commands.clone(),
                    remote_url.clone(),
                ))
                .child(Tooltip::plain(
                    "profile-detail-copy-url-tip",
                    IconButton::new(
                        "profile-detail-copy-url",
                        copy_label.clone(),
                        symbol_icon(Symbol::CONTENT_COPY),
                    )
                    .size(ControlSize::ExtraSmall)
                    .on_activate(move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(remote_url.clone()));
                        copy_cmds
                            .notify_info(rust_i18n::t!("profiles.copy_url_toast").into_owned());
                    }),
                    copy_label,
                ))
                .into_any_element()
        } else {
            Text::body_medium(source_label)
                .wrap()
                .max_lines(2)
                .color(ColorRole::OnSurface)
                .into_any_element()
        };

        let mut info_group = SegmentedGroup::new()
            .row(
                SegmentedRow::new()
                    .padding_x(px(16.0))
                    .padding_y(px(12.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                Text::label_medium(
                                    rust_i18n::t!("profiles.sheet.status").into_owned(),
                                )
                                .color(ColorRole::OnSurfaceVariant),
                            )
                            .child(status_pill),
                    ),
            )
            .row(detail_row(
                rust_i18n::t!("profiles.sheet.profile_id").into_owned(),
                Text::title_small(entry.id.clone())
                    .emphasized(true)
                    .color(ColorRole::OnSurface),
            ))
            .row(detail_row(
                rust_i18n::t!("profiles.sheet.source").into_owned(),
                source_value,
            ));

        if accept_invalid_certs {
            let tls_label = rust_i18n::t!("profiles.sheet.tls_verification").into_owned();
            let disabled_label =
                rust_i18n::t!("profiles.sheet.tls_verification_disabled").into_owned();
            let accessible_label = format!("{tls_label}: {disabled_label}");
            let tls_row = div()
                .id("profile-detail-invalid-certs")
                .role(Role::Status)
                .aria_label(accessible_label)
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(Text::label_medium(tls_label).color(ColorRole::OnSurfaceVariant))
                .child(Tooltip::plain(
                    "profile-detail-invalid-certs-tip",
                    TonalPill::new(disabled_label)
                        .tone(TonalPillTone::Warning)
                        .leading_icon(symbol_icon(Symbol::WARNING).size(px(13.0))),
                    rust_i18n::t!("profiles.meta_sheet.accept_invalid_certs_tooltip").into_owned(),
                ));
            #[cfg(any(test, feature = "test-support"))]
            let tls_row = {
                use gpui_base::TestSupportExt as _;
                tls_row.test_support()
            };
            info_group = info_group.row(
                SegmentedRow::new()
                    .padding_x(px(16.0))
                    .padding_y(px(12.0))
                    .child(tls_row),
            );
        }

        if let Some(diag) = fetch_diag.as_ref() {
            let fetch_label = rust_i18n::t!("profiles.sheet.last_fetch").into_owned();
            let duration_label = rust_i18n::t!(
                "profiles.sheet.fetch_duration_ms",
                ms = diag.total_duration_ms
            )
            .into_owned();
            let (route_pill_text, route_pill_tone) = match diag.used_route {
                Some(route) => (
                    format!("{} · {duration_label}", fetch_route_label(route)),
                    TonalPillTone::Primary,
                ),
                None => (
                    format!(
                        "{} · {duration_label}",
                        rust_i18n::t!("profiles.sheet.fetch_status_failed")
                    ),
                    TonalPillTone::Error,
                ),
            };
            let not_modified_label = diag
                .not_modified
                .then(|| rust_i18n::t!("profiles.sheet.fetch_status_not_modified").into_owned());
            let accessible_label = match not_modified_label.as_deref() {
                Some(badge) => format!("{fetch_label}: {route_pill_text} · {badge}"),
                None => format!("{fetch_label}: {route_pill_text}"),
            };
            let mut pills = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(6.0))
                .child(TonalPill::new(route_pill_text).tone(route_pill_tone));
            if let Some(badge) = not_modified_label {
                pills = pills.child(TonalPill::new(badge).tone(TonalPillTone::Success));
            }
            let tooltip_text = format_fetch_diagnostics_tooltip(diag);
            let fetch_row = div()
                .id("profile-detail-fetch-diag")
                .role(Role::Status)
                .aria_label(accessible_label)
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(Text::label_medium(fetch_label).color(ColorRole::OnSurfaceVariant))
                .child(Tooltip::plain(
                    "profile-detail-fetch-diag-tip",
                    pills,
                    tooltip_text,
                ));
            #[cfg(any(test, feature = "test-support"))]
            let fetch_row = {
                use gpui_base::TestSupportExt as _;
                fetch_row.test_support()
            };
            info_group = info_group.row(
                SegmentedRow::new()
                    .padding_x(px(16.0))
                    .padding_y(px(12.0))
                    .child(fetch_row),
            );
        }

        if let Some(review) = &self.inbounds {
            let weak = cx.weak_entity();
            let label = rust_i18n::t!("profiles.inbounds.allow").into_owned();
            let counts = [
                (
                    rust_i18n::t!("profiles.inbounds.listeners"),
                    review.listeners,
                ),
                (rust_i18n::t!("profiles.inbounds.tunnels"), review.tunnels),
            ]
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .map(|(label, count)| format!("{label} {count}"))
            .collect::<Vec<_>>()
            .join("  ·  ");
            info_group = info_group.row(
                SegmentedRow::new()
                    .padding_x(px(16.))
                    .padding_y(px(12.))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(Text::title_small(label.clone()))
                                    .child(Text::body_medium(counts).color(ColorRole::Primary)),
                            )
                            .child(
                                Switch::new("profile-inbound-grant", label, review.allowed)
                                    .show_label(false)
                                    .disabled(self.updating_inbounds)
                                    .on_change(move |enabled, _, cx| {
                                        let _ = weak.update(cx, |sheet, cx| {
                                            sheet.apply_inbounds(enabled, cx)
                                        });
                                    }),
                            ),
                    ),
            );
        }

        let info_group = info_group
            .row(detail_row(
                rust_i18n::t!("profiles.sheet.yaml_file").into_owned(),
                Text::title_small(entry.file_name.clone())
                    .emphasized(true)
                    .color(ColorRole::OnSurface),
            ))
            .row(detail_row(
                rust_i18n::t!("profiles.sheet.merge_override").into_owned(),
                Text::body_medium(
                    entry
                        .merge_file_name
                        .clone()
                        .unwrap_or_else(|| none_label.clone()),
                )
                .color(ColorRole::OnSurface),
            ))
            .row(detail_row(
                rust_i18n::t!("profiles.sheet.script_override").into_owned(),
                Text::body_medium(entry.script_file_name.clone().unwrap_or(none_label))
                    .color(ColorRole::OnSurface),
            ));

        let mut content = SheetBody::new().child(info_group);

        if let Some(u) = usage.as_ref() {
            let used_bytes = u.upload_bytes.saturating_add(u.download_bytes);
            let quota_value = match u.total_bytes.filter(|&b| b > 0) {
                Some(total) => format!("{} / {}", format_bytes(used_bytes), format_bytes(total)),
                None => format!(
                    "{} ({})",
                    format_bytes(used_bytes),
                    rust_i18n::t!("profiles.quota_unlimited_value").into_owned()
                ),
            };

            let expiry_status = classify_expiration(u.expire_unix_secs, now_unix);
            let (expiry_value, expiry_tone) = match (expiry_status, u.expire_unix_secs) {
                (ExpirationStatus::Never, _) | (_, None) => (
                    rust_i18n::t!("common.never").into_owned(),
                    TonalPillTone::Neutral,
                ),
                (ExpirationStatus::Expired, Some(expire)) => (
                    rust_i18n::t!("profiles.expired_label", date = format_unix_date(expire))
                        .into_owned(),
                    TonalPillTone::Error,
                ),
                (ExpirationStatus::ExpiringSoon, Some(expire)) => {
                    (format_unix_date(expire), TonalPillTone::Warning)
                }
                (_, Some(expire)) => (format_unix_date(expire), TonalPillTone::Primary),
            };

            let mut quota_inner = div().w_full().flex().flex_col().gap(px(8.0)).child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        Text::label_medium(
                            rust_i18n::t!("profiles.sheet.traffic_quota").into_owned(),
                        )
                        .color(ColorRole::OnSurfaceVariant),
                    )
                    .child(
                        Text::title_small(quota_value)
                            .emphasized(true)
                            .color(ColorRole::OnSurface),
                    ),
            );

            if let Some(fraction) = compute_quota_fraction(u) {
                quota_inner = quota_inner.child(
                    WavyQuotaBar::new(
                        "profile-detail-quota-progress",
                        rust_i18n::t!("profiles.quota_label").into_owned(),
                    )
                    .value(fraction)
                    .tone(quota_tone(fraction))
                    .animate_wave(active),
                );
            }

            quota_inner = quota_inner.child(
                Text::label_medium(
                    rust_i18n::t!(
                        "profiles.sheet.recorded_usage",
                        down = format_bytes(u.download_bytes),
                        up = format_bytes(u.upload_bytes)
                    )
                    .into_owned(),
                )
                .color_override(tokens.on_surface_variant),
            );

            let usage_group = SegmentedGroup::new()
                .row(
                    SegmentedRow::new()
                        .padding_x(px(16.0))
                        .padding_y(px(14.0))
                        .child(quota_inner),
                )
                .row(
                    SegmentedRow::new()
                        .padding_x(px(16.0))
                        .padding_y(px(12.0))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .child(
                                    Text::label_medium(
                                        rust_i18n::t!("profiles.sheet.expires").into_owned(),
                                    )
                                    .color(ColorRole::OnSurfaceVariant),
                                )
                                .child(TonalPill::new(expiry_value).tone(expiry_tone)),
                        ),
                )
                .row(
                    SegmentedRow::new()
                        .padding_x(px(16.0))
                        .padding_y(px(12.0))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .child(
                                    Text::label_medium(
                                        rust_i18n::t!("profiles.sheet.last_updated").into_owned(),
                                    )
                                    .color(ColorRole::OnSurfaceVariant),
                                )
                                .child(
                                    Text::label_large(format_unix_datetime(u.updated_at_unix_secs))
                                        .emphasized(true)
                                        .color(ColorRole::OnSurface),
                                ),
                        ),
                );

            content = content.child(usage_group);
        }

        div().id("profile-detail-sheet").w_full().child(content)
    }
}
