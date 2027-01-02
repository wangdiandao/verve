//! Window-scoped toast and profile focus delivery, including messages queued while hidden.

use crate::bridge::{CommandDispatcher, ToastAction, ToastNotification, coalesce_toast_backlog};
use crate::shell::nav::RouteId;
use crate::shell::update_dialog::{
    AutoUpdatePromptedVersion, open_update_dialog, should_auto_prompt_update,
};
use gpui::{Context, Entity, Global, WeakEntity, Window};
use gpui_material::{SemanticTone, Snackbar, SnackbarHost, SnackbarId};
use std::time::Duration;

use super::AppShell;

const INFO_SNACKBAR_TIMEOUT: Duration = Duration::from_millis(2500);
const ERROR_SNACKBAR_TIMEOUT: Duration = Duration::from_secs(5);

/// One-time per-session guard ensuring startup global hotkey registration failures emit at most
/// one toast on the first window open (closing/reopening the main window does not repeat it).
struct StartupHotkeyErrorsNotified;

impl Global for StartupHotkeyErrorsNotified {}

enum Message {
    Toast(ToastNotification),
    FocusProfile(String),
}

pub(super) fn listen(
    commands: &CommandDispatcher,
    snackbar_host: &Entity<SnackbarHost>,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) -> gpui::Task<()> {
    let toast_rx = commands.subscribe_toasts();
    let profile_focus_rx = commands.subscribe_profile_focus();
    let toast_commands = commands.clone();
    let snackbar_weak = snackbar_host.downgrade();
    let weak_shell_focus = cx.weak_entity();

    window.spawn(cx, async move |cx| {
        let backlog = std::iter::from_fn(|| toast_rx.try_recv().ok()).collect();
        // Replay the newest pending deep link after the coalesced notifications.
        let pending_focus = std::iter::from_fn(|| profile_focus_rx.try_recv().ok()).last();
        let mut replay = coalesce_toast_backlog(backlog)
            .into_iter()
            .map(Message::Toast)
            .chain(pending_focus.map(Message::FocusProfile));
        let mut active_error_id = None;
        loop {
            let message = match replay.next() {
                Some(message) => message,
                None => tokio::select! {
                    result = toast_rx.recv() => match result {
                        Ok(toast) => Message::Toast(toast),
                        Err(_) => break,
                    },
                    result = profile_focus_rx.recv() => match result {
                        Ok(id) => Message::FocusProfile(id),
                        Err(_) => break,
                    },
                },
            };
            let updated = cx.update(|window, cx| match message {
                Message::Toast(toast) => {
                    let _ = snackbar_weak.update(cx, |host, cx| {
                        dispatch_toast_snackbar_with_commands(
                            host,
                            toast,
                            Some((&toast_commands, &weak_shell_focus)),
                            &mut active_error_id,
                            window,
                            cx,
                        );
                    });
                }
                Message::FocusProfile(profile_id) => {
                    let _ = weak_shell_focus.update(cx, |shell, cx| {
                        shell.navigate_to_profile(profile_id, window, cx)
                    });
                }
            });
            if updated.is_err() {
                break;
            }
        }
    })
}

impl AppShell {
    pub(super) fn maybe_notify_startup_hotkey_errors(&self, cx: &mut Context<Self>) {
        if cx.has_global::<StartupHotkeyErrorsNotified>() {
            return;
        }
        let count = self
            .store
            .read(cx)
            .settings()
            .hotkey_registration_errors
            .len();
        if count == 0 {
            return;
        }
        cx.set_global(StartupHotkeyErrorsNotified);
        self.commands.notify_error(
            rust_i18n::t!(
                "settings.hotkeys.startup_registration_failed_toast",
                count = count
            )
            .into_owned(),
        );
    }

    pub(super) fn maybe_auto_prompt_update(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_host.read(cx).is_open(cx) {
            return;
        }
        let (update, auto_check, skipped) = {
            let store = self.store.read(cx);
            (
                store.runtime().update.clone(),
                store.settings().local.auto_check_updates,
                store.settings().local.skipped_update_version.clone(),
            )
        };
        let already_prompted = cx
            .try_global::<AutoUpdatePromptedVersion>()
            .and_then(|g| g.0.clone());

        if !should_auto_prompt_update(
            update.latest.as_ref(),
            &update.stage,
            update.triggered_automatically,
            auto_check,
            skipped.as_deref(),
            already_prompted.as_deref(),
        ) {
            return;
        }
        if let Some(latest) = update.latest.as_ref() {
            cx.set_global(AutoUpdatePromptedVersion(Some(
                latest.latest_version.clone(),
            )));
            let _ = open_update_dialog(
                self.store.clone(),
                self.commands.clone(),
                self.shell_handle.clone(),
                window,
                cx,
            );
        }
    }
}

#[cfg(test)]
fn dispatch_toast_snackbar(
    host: &mut SnackbarHost,
    toast: ToastNotification,
    active_error_id: &mut Option<SnackbarId>,
    window: &mut Window,
    cx: &mut Context<SnackbarHost>,
) {
    dispatch_toast_snackbar_with_commands(host, toast, None, active_error_id, window, cx);
}

fn dispatch_toast_snackbar_with_commands(
    host: &mut SnackbarHost,
    toast: ToastNotification,
    commands: Option<(&CommandDispatcher, &WeakEntity<AppShell>)>,
    active_error_id: &mut Option<SnackbarId>,
    window: &mut Window,
    cx: &mut Context<SnackbarHost>,
) {
    let has_action = toast.action.is_some();
    let mut snackbar = if toast.is_error {
        Snackbar::new(toast.message)
            .tone(SemanticTone::Danger)
            .timeout(Some(ERROR_SNACKBAR_TIMEOUT))
    } else {
        Snackbar::new(toast.message)
            .tone(SemanticTone::Default)
            .timeout(Some(if has_action {
                ERROR_SNACKBAR_TIMEOUT
            } else {
                INFO_SNACKBAR_TIMEOUT
            }))
    };

    if let (Some(action), Some((cmds, shell))) = (toast.action, commands) {
        let cmds = cmds.clone();
        match action {
            ToastAction::OpenOverview => {
                let shell = shell.clone();
                snackbar = snackbar.action(
                    rust_i18n::t!("command_palette.items.go_overview").into_owned(),
                    move |window, cx| {
                        let _ = shell
                            .update(cx, |this, cx| this.navigate(RouteId::Overview, window, cx));
                    },
                );
            }
            ToastAction::ActivateProfile(profile_id) => {
                snackbar = snackbar.action(
                    rust_i18n::t!("profiles.activate_btn").into_owned(),
                    move |_, _| {
                        cmds.activate_profile(profile_id.clone());
                    },
                );
            }
            ToastAction::RefreshProfile(profile_id) => {
                snackbar = snackbar.action(
                    rust_i18n::t!("profiles.toast_update_btn").into_owned(),
                    move |_, _| {
                        cmds.refresh_profile(profile_id.clone());
                    },
                );
            }
        }
    }

    if toast.is_error {
        host.clear_queue(cx);
        let id = host.replace(snackbar, window, cx);
        *active_error_id = Some(id);
    } else if host
        .current()
        .is_some_and(|(id, _)| Some(id) == *active_error_id)
    {
        host.clear_queue(cx);
        host.enqueue(snackbar, window, cx);
    } else {
        *active_error_id = None;
        host.clear_queue(cx);
        host.replace(snackbar, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use gpui::{AppContext, TestAppContext, WindowOptions};
    use verve_ui_kit::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme, init_ui_kit};

    fn toast(message: &str, is_error: bool) -> ToastNotification {
        ToastNotification {
            message: message.to_owned(),
            is_error,
            action: None,
        }
    }

    #[gpui::test]
    fn dispatch_toast_snackbar_replaces_info_and_protects_active_error(cx: &mut TestAppContext) {
        assert_eq!(INFO_SNACKBAR_TIMEOUT, Duration::from_millis(2500));
        assert_eq!(ERROR_SNACKBAR_TIMEOUT, Duration::from_secs(5));

        cx.update(|cx| {
            let light = build_material_theme(AppearanceMode::Light, Some(DEFAULT_SEED_ARGB), false);
            init_ui_kit(light, cx);
            cx.set_reduce_motion(true);
        });

        use gpui_material::test::TestAppContextExt as _;

        let (window, host) = cx.open_material_window(WindowOptions::default(), |_window, cx| {
            cx.new(|_| SnackbarHost::default())
        });

        let mut active_error_id: Option<SnackbarId> = None;

        cx.update_window(window, |_, window, cx| {
            host.update(cx, |host, cx| {
                // 1. Rapid info toasts immediately replace each other with pending_len() == 0.
                dispatch_toast_snackbar(
                    host,
                    toast("Saved 1", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                dispatch_toast_snackbar(
                    host,
                    toast("Saved 2", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                dispatch_toast_snackbar(
                    host,
                    toast("Saved 3", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Saved 3")
                );
                assert_eq!(host.pending_len(), 0);
                assert!(active_error_id.is_none());

                // 2. Error toast immediately replaces an active info toast and clears pending.
                dispatch_toast_snackbar(
                    host,
                    toast("Kernel error 1", true),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Kernel error 1")
                );
                assert_eq!(host.pending_len(), 0);
                assert_eq!(host.current().map(|(id, _)| id), active_error_id);

                // 3. Multiple info toasts behind an active error keep the error visible and
                //    coalesce behind it to pending_len() == 1 (the latest info message).
                dispatch_toast_snackbar(
                    host,
                    toast("Queued info A", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                dispatch_toast_snackbar(
                    host,
                    toast("Queued info B", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Kernel error 1")
                );
                assert_eq!(host.pending_len(), 1);

                // A newer error toast replaces the active error and clears pending entries.
                dispatch_toast_snackbar(
                    host,
                    toast("Kernel error 2", true),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Kernel error 2")
                );
                assert_eq!(host.pending_len(), 0);
                assert_eq!(host.current().map(|(id, _)| id), active_error_id);

                // Queue multiple info toasts behind Kernel error 2 so only the latest survives.
                dispatch_toast_snackbar(
                    host,
                    toast("Stale info", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                dispatch_toast_snackbar(
                    host,
                    toast("Latest info", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Kernel error 2")
                );
                assert_eq!(host.pending_len(), 1);

                // 4. Dismissing the active error promotes the coalesced latest info toast, and
                //    subsequent info toasts resume immediate replacement.
                host.dismiss(window, cx);
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Latest info")
                );
                assert_eq!(host.pending_len(), 0);

                dispatch_toast_snackbar(
                    host,
                    toast("Immediate replacement", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Immediate replacement")
                );
                assert_eq!(host.pending_len(), 0);
                assert!(active_error_id.is_none());

                // 5. Dismissing an error toast with nothing queued clears active state cleanly so
                //    subsequent info toasts also resume immediate replacement.
                dispatch_toast_snackbar(
                    host,
                    toast("Transient error", true),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert!(active_error_id.is_some());
                host.dismiss(window, cx);
                assert!(host.current().is_none());

                dispatch_toast_snackbar(
                    host,
                    toast("Post-dismiss info 1", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                dispatch_toast_snackbar(
                    host,
                    toast("Post-dismiss info 2", false),
                    &mut active_error_id,
                    window,
                    cx,
                );
                assert_eq!(
                    host.current().map(|(_, s)| s.message().as_ref()),
                    Some("Post-dismiss info 2")
                );
                assert_eq!(host.pending_len(), 0);
                assert!(active_error_id.is_none());
            });
        })
        .unwrap();

        cx.update_window(window, |_, window, _| {
            window.remove_window();
        })
        .unwrap();
        cx.run_until_parked();
    }
}
