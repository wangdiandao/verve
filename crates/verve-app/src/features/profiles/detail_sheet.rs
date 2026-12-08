//! Scoped read-only detail sheet for inspecting a registered profile's metadata and usage,
//! styled with Concept C ("Editorial Sanctuary") `SegmentedGroup` / `SegmentedRow` containment
//! and animated `WavyQuotaBar` progress.

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, Styled, Window, div, px,
};
use gpui_material::Text;
use gpui_material::theme::ColorRole;
use verve_core::config::{ProfileEntry, ProfileSource, ProfileUsage};
use verve_ui_kit::{
    SegmentedGroup, SegmentedRow, SheetBody, TonalPill, TonalPillTone, WavyQuotaBar, format_bytes,
    format_unix_date, format_unix_datetime, theme_tokens,
};

use crate::features::profile_metrics::current_unix_secs;

use super::{ExpirationStatus, classify_expiration, compute_quota_fraction, quota_tone};

pub(super) struct ProfileDetailSheet {
    pub(super) entry: ProfileEntry,
    pub(super) usage: Option<ProfileUsage>,
    pub(super) active: bool,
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

impl Render for ProfileDetailSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let now_unix = current_unix_secs();

        let source_label = match &self.entry.source {
            ProfileSource::Local => rust_i18n::t!("profiles.sheet.source_local").into_owned(),
            ProfileSource::Remote {
                url,
                update_interval_mins,
                ..
            } => rust_i18n::t!(
                "profiles.sheet.source_remote",
                url = url,
                mins = update_interval_mins.unwrap_or(0)
            )
            .into_owned(),
        };

        let none_label = rust_i18n::t!("common.none").into_owned();
        let status_pill = if self.active {
            TonalPill::new(rust_i18n::t!("profiles.status.active").into_owned())
                .tone(TonalPillTone::Success)
                .leading_dot(true)
        } else {
            TonalPill::new(rust_i18n::t!("profiles.status.inactive").into_owned())
                .tone(TonalPillTone::Neutral)
        };

        let info_group = SegmentedGroup::new()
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
                Text::title_small(self.entry.id.clone())
                    .emphasized(true)
                    .color(ColorRole::OnSurface),
            ))
            .row(detail_row(
                rust_i18n::t!("profiles.sheet.source").into_owned(),
                Text::body_medium(source_label)
                    .wrap()
                    .max_lines(2)
                    .color(ColorRole::OnSurface),
            ))
            .row(detail_row(
                rust_i18n::t!("profiles.sheet.yaml_file").into_owned(),
                Text::title_small(self.entry.file_name.clone())
                    .emphasized(true)
                    .color(ColorRole::OnSurface),
            ))
            .row(detail_row(
                rust_i18n::t!("profiles.sheet.merge_override").into_owned(),
                Text::body_medium(
                    self.entry
                        .merge_file_name
                        .clone()
                        .unwrap_or_else(|| none_label.clone()),
                )
                .color(ColorRole::OnSurface),
            ))
            .row(detail_row(
                rust_i18n::t!("profiles.sheet.script_override").into_owned(),
                Text::body_medium(self.entry.script_file_name.clone().unwrap_or(none_label))
                    .color(ColorRole::OnSurface),
            ));

        let mut content = SheetBody::new().child(info_group);

        if let Some(u) = self.usage.as_ref() {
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
                    .animate_wave(self.active),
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
