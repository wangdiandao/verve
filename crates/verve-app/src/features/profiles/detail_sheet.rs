//! Scoped read-only detail sheet for inspecting a registered profile's metadata and usage.

use gpui::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, Styled, Window,
    div, px,
};
use gpui_material::LinearProgress;
use verve_core::config::{ProfileEntry, ProfileSource, ProfileUsage};
use verve_ui_kit::{
    MetricTile, SheetBody, format_bytes, format_unix_date, format_unix_datetime, theme_tokens,
};

use crate::features::profile_metrics::current_unix_secs;

use super::{ExpirationStatus, classify_expiration, compute_quota_fraction, quota_tone};

pub(super) struct ProfileDetailSheet {
    pub(super) entry: ProfileEntry,
    pub(super) usage: Option<ProfileUsage>,
    pub(super) active: bool,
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
        let status_label = if self.active {
            rust_i18n::t!("profiles.status.active").into_owned()
        } else {
            rust_i18n::t!("profiles.status.inactive").into_owned()
        };

        let mut content = SheetBody::new()
            .child(MetricTile::new(
                rust_i18n::t!("profiles.sheet.profile_id").into_owned(),
                self.entry.id.clone(),
            ))
            .child(MetricTile::new(
                rust_i18n::t!("profiles.sheet.status").into_owned(),
                status_label,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(12.0))
                    .bg(tokens.surface_container)
                    .border_1()
                    .border_color(tokens.outline_variant)
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child(rust_i18n::t!("profiles.sheet.source").into_owned()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_surface)
                            .child(source_label),
                    ),
            )
            .child(MetricTile::new(
                rust_i18n::t!("profiles.sheet.yaml_file").into_owned(),
                self.entry.file_name.clone(),
            ))
            .child(MetricTile::new(
                rust_i18n::t!("profiles.sheet.merge_override").into_owned(),
                self.entry
                    .merge_file_name
                    .clone()
                    .unwrap_or_else(|| none_label.clone()),
            ))
            .child(MetricTile::new(
                rust_i18n::t!("profiles.sheet.script_override").into_owned(),
                self.entry.script_file_name.clone().unwrap_or(none_label),
            ));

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
            let expiry_value = match (expiry_status, u.expire_unix_secs) {
                (ExpirationStatus::Never, _) | (_, None) => {
                    rust_i18n::t!("common.never").into_owned()
                }
                (ExpirationStatus::Expired, Some(expire)) => {
                    rust_i18n::t!("profiles.expired_label", date = format_unix_date(expire))
                        .into_owned()
                }
                (_, Some(expire)) => format_unix_date(expire),
            };

            let usage_tile = MetricTile::new(
                rust_i18n::t!("profiles.sheet.traffic_quota").into_owned(),
                quota_value,
            )
            .sublabel(
                rust_i18n::t!(
                    "profiles.sheet.recorded_usage",
                    down = format_bytes(u.download_bytes),
                    up = format_bytes(u.upload_bytes)
                )
                .into_owned(),
            );
            if let Some(fraction) = compute_quota_fraction(u) {
                content = content.child(usage_tile).child(
                    LinearProgress::new(
                        "profile-detail-quota-progress",
                        rust_i18n::t!("profiles.quota_label").into_owned(),
                    )
                    .value(fraction)
                    .tone(quota_tone(fraction)),
                );
            } else {
                content = content.child(usage_tile);
            }

            let mut expires_tile = MetricTile::new(
                rust_i18n::t!("profiles.sheet.expires").into_owned(),
                expiry_value,
            );
            if expiry_status == ExpirationStatus::Expired {
                expires_tile = expires_tile.value_role(gpui_material::theme::ColorRole::Error);
            }

            content = content.child(expires_tile).child(MetricTile::new(
                rust_i18n::t!("profiles.sheet.last_updated").into_owned(),
                format_unix_datetime(u.updated_at_unix_secs),
            ));
        }

        div().id("profile-detail-sheet").w_full().child(content)
    }
}
