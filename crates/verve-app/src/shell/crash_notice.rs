//! One-time "Verve closed unexpectedly last time" notice backed by [`crate::crash`] records.

use gpui::{AnyElement, App, Context, Global, IntoElement, ParentElement, Styled, div, px};
use gpui_material::theme::CornerShape;
use gpui_material::{Banner, BannerColors, Button, ControlSize, SemanticTone};
use gpui_material_symbols::Symbol;

use crate::bridge::CommandDispatcher;
use crate::crash::CrashNotice;
use crate::features::settings::SettingsCategory;
use crate::shell::AppShell;
use crate::shell::nav::symbol_icon;
use crate::shell::os_open;

/// Global holding the crash notice found at startup until the user dismisses or acts on it.
///
/// The underlying crash records are acknowledged on disk as soon as they are found, so the notice
/// is offered once even if Verve stays in the tray and the window is opened later.
#[derive(Debug, Default)]
pub struct PendingCrashNotice(pub Option<CrashNotice>);

impl Global for PendingCrashNotice {}

/// Returns the pending crash notice, if any.
#[must_use]
pub fn pending_crash_notice(cx: &App) -> Option<&CrashNotice> {
    cx.try_global::<PendingCrashNotice>()
        .and_then(|notice| notice.0.as_ref())
}

/// Clears the pending crash notice.
pub fn dismiss_crash_notice(cx: &mut App) {
    cx.set_global(PendingCrashNotice(None));
}

/// Renders the crash notice banner for [`AppShell`] when a notice is pending.
pub(crate) fn render_crash_notice_banner(
    commands: &CommandDispatcher,
    cx: &mut Context<AppShell>,
) -> Option<AnyElement> {
    let notice = pending_crash_notice(cx)?.clone();
    let file = notice
        .latest
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let message = if notice.count > 1 {
        rust_i18n::t!(
            "shell.crash_notice.body_many",
            file = file,
            count = notice.count
        )
    } else {
        rust_i18n::t!("shell.crash_notice.body", file = file)
    }
    .into_owned();

    let logs_dir = notice.logs_dir.clone();
    let open_logs_commands = commands.clone();
    let open_logs = Button::outlined(
        "shell-crash-open-logs",
        rust_i18n::t!("shell.crash_notice.open_logs").into_owned(),
    )
    .size(ControlSize::Small)
    .tone(SemanticTone::Warning)
    .leading_icon(symbol_icon(Symbol::FOLDER_OPEN))
    .on_activate(move |_, _| {
        if let Err(err) = os_open::open_path(&logs_dir) {
            open_logs_commands.notify_error(
                rust_i18n::t!("settings.maintenance.logs_dirs.open_dir_error", error = err)
                    .into_owned(),
            );
        }
    });

    let export_weak = cx.weak_entity();
    let export = Button::filled(
        "shell-crash-export-diagnostics",
        rust_i18n::t!("shell.crash_notice.export_diagnostics").into_owned(),
    )
    .size(ControlSize::Small)
    .tone(SemanticTone::Warning)
    .leading_icon(symbol_icon(Symbol::DESCRIPTION))
    .on_activate(move |window, cx| {
        dismiss_crash_notice(cx);
        let _ = export_weak.update(cx, |shell, cx| {
            shell.navigate_to_settings_category(SettingsCategory::Maintenance, window, cx);
        });
    });

    let dismiss_weak = cx.weak_entity();
    let banner = Banner::new("shell-crash-notice-banner", message)
        .title(rust_i18n::t!("shell.crash_notice.title").into_owned())
        .tone(SemanticTone::Warning)
        .shape(CornerShape::Radii([20.0; 4]))
        .colors(BannerColors {
            border: Some(gpui::transparent_black()),
            ..Default::default()
        })
        .icon(symbol_icon(Symbol::WARNING))
        .actions_content(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(export)
                .child(open_logs),
        )
        .dismiss_label(rust_i18n::t!("shell.crash_notice.dismiss").into_owned())
        .on_dismiss(move |_, cx| {
            dismiss_crash_notice(cx);
            let _ = dismiss_weak.update(cx, |_, cx| cx.notify());
        });

    Some(
        div()
            .flex_none()
            .w_full()
            .max_w(px(840.0))
            .mx_auto()
            .px(px(28.0))
            .pt(px(8.0))
            .child(banner)
            .into_any_element(),
    )
}
