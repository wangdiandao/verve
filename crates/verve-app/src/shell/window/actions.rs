//! Shell commands and in-flight guards for kernel controls and fault recovery.

use super::AppShell;
use crate::bridge::{
    CommandDispatcher, LOOPBACK_PROXY_HOST, TerminalShell, UiStore, format_terminal_proxy_command,
};
use crate::shell::nav::RouteId;
use crate::shell::sheet_host::ConfirmDialogSpec;
use gpui::{App, ClipboardItem, Context, Entity, Window};
use verve_core::{CoreError, ServiceControlAction, TunUnavailableReason};

/// Kernel lifecycle action invoked from the top-bar split button or its dropdown menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopbarKernelAction {
    /// Start the supervised proxy kernel.
    Start,
    /// Stop the supervised proxy kernel.
    Stop,
    /// Restart the supervised proxy kernel cleanly.
    Restart,
}

pub(super) fn copy_terminal_proxy(
    store: &Entity<UiStore>,
    commands: &CommandDispatcher,
    mixed_port: u16,
    cx: &mut App,
) {
    let shell =
        TerminalShell::resolve_preferred(store.read(cx).settings().local.terminal_shell.as_deref());
    let cmd = format_terminal_proxy_command(shell, LOOPBACK_PROXY_HOST, mixed_port);
    cx.write_to_clipboard(ClipboardItem::new_string(cmd));
    commands.notify_info(
        rust_i18n::t!("overview.terminal_proxy.copied", shell = shell.label()).into_owned(),
    );
}

impl AppShell {
    /// Triggers kernel start, stop, or restart from the top-bar split button with an in-flight
    /// guard and visible loading spinner.
    pub fn trigger_topbar_kernel_action(
        &mut self,
        action: TopbarKernelAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.kernel_action_busy || self.alert_action_busy {
            return false;
        }
        self.kernel_action_busy = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res: Result<(), verve_core::CoreError> = match action {
                    TopbarKernelAction::Start => commands.request_start_kernel().await.map(|_| ()),
                    TopbarKernelAction::Stop => commands.request_stop_kernel().await,
                    TopbarKernelAction::Restart => {
                        commands.request_restart_kernel().await.map(|_| ())
                    }
                };
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel_action_busy = false;
                        match res {
                            Ok(()) => {
                                let toast_key = match action {
                                    TopbarKernelAction::Start => {
                                        "settings.kernel.kernel_started_toast"
                                    }
                                    TopbarKernelAction::Stop => {
                                        "settings.kernel.kernel_stopped_toast"
                                    }
                                    TopbarKernelAction::Restart => {
                                        "shell.runtime_alert.restarted_toast"
                                    }
                                };
                                this.commands
                                    .notify_info(rust_i18n::t!(toast_key).into_owned());
                            }
                            Err(err) => {
                                this.commands.notify_core_error(&err);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Triggers an on-demand egress IP lookup from the top-bar kernel menu.
    ///
    /// Shares the in-memory `RuntimeSlice::exit_ip` state with Overview; when triggered from a
    /// non-Overview route, surfaces the result or error in a toast.
    pub fn trigger_topbar_exit_ip_lookup(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.store.read(cx).runtime().exit_ip_loading {
            return false;
        }
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.lookup_exit_ip().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        let on_overview = this.active_route() == RouteId::Overview;
                        if !on_overview {
                            match res {
                                Ok(info) => {
                                    let route =
                                        crate::features::overview::format_exit_ip_route_label(
                                            &info,
                                        );
                                    let summary =
                                        crate::features::overview::format_exit_ip_summary(&info);
                                    this.commands.notify_info(format!("{summary} · {route}"));
                                }
                                Err(err) => {
                                    this.commands.notify_core_error(&err);
                                }
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Triggers kernel restart from the runtime alert banner with an in-flight guard.
    pub fn trigger_alert_restart_kernel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.run_recovery(
            "shell.runtime_alert.restarted_toast",
            async |commands| commands.request_restart_kernel().await.map(|_| ()),
            window,
            cx,
        )
    }

    /// Triggers privileged service repair/reinstall from the runtime alert banner with an in-flight guard.
    pub fn trigger_alert_repair_service(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.run_recovery(
            "shell.runtime_alert.repaired_toast",
            async |commands| {
                commands
                    .request_service_action(ServiceControlAction::Install)
                    .await
                    .map(|_| ())
            },
            window,
            cx,
        )
    }

    /// Switches from Service Mode back to Direct Mode (and starts the kernel if an active profile
    /// is configured) from the runtime alert banner, used by portable installs on hosts without
    /// `verve-service`.
    pub fn trigger_alert_switch_to_direct_mode(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let should_start_after = {
            let runtime = self.store.read(cx).runtime();
            !runtime.kernel_running && runtime.active_profile_id.is_some()
        };

        self.run_recovery(
            "shell.runtime_alert.switched_to_direct_toast",
            async move |commands| {
                commands.request_set_service_mode(false).await?;
                if should_start_after {
                    commands.request_start_kernel().await?;
                }
                Ok(())
            },
            window,
            cx,
        )
    }

    fn run_recovery(
        &mut self,
        toast_key: &'static str,
        action: impl AsyncFnOnce(CommandDispatcher) -> Result<(), CoreError> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.alert_action_busy {
            return false;
        }
        self.alert_action_busy = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = action(commands).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.alert_action_busy = false;
                        match res {
                            Ok(()) => this
                                .commands
                                .notify_info(rust_i18n::t!(toast_key).into_owned()),
                            Err(err) => {
                                this.commands.notify_core_error(&err);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    pub(super) fn toggle_tun_from_shell(
        &mut self,
        enable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_set_tun_enabled(enable).await;
                let _ = cx.update(|window, cx| {
                    if let Err(err) = res {
                        if enable
                            && let CoreError::TunUnavailable(
                                reason @ (TunUnavailableReason::ServiceNotInstalled
                                | TunUnavailableReason::ServiceNeedsRepair),
                            ) = err
                        {
                            let _ = weak.update(cx, |shell, cx| {
                                shell.open_tun_service_confirm_from_shell(reason, window, cx);
                            });
                        } else {
                            commands.notify_core_error(&err);
                        }
                    }
                });
            })
            .detach();
    }

    fn open_tun_service_confirm_from_shell(
        &self,
        reason: TunUnavailableReason,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title_key, desc_key, confirm_key) = match reason {
            TunUnavailableReason::ServiceNeedsRepair => (
                "overview.tun.repair_service_title",
                "overview.tun.repair_service_desc",
                "overview.tun.repair_service_confirm",
            ),
            _ => (
                "overview.tun.install_service_title",
                "overview.tun.install_service_desc",
                "overview.tun.install_service_confirm",
            ),
        };
        let commands = self.commands.clone();
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!(title_key).into_owned(),
            rust_i18n::t!(desc_key).into_owned(),
            rust_i18n::t!(confirm_key).into_owned(),
            move |window, cx| {
                let commands = commands.clone();
                window
                    .spawn(cx, async move |_| {
                        match commands
                            .request_service_action(ServiceControlAction::InstallAndEnableTun)
                            .await
                        {
                            Ok(_) => {
                                commands.notify_info(
                                    rust_i18n::t!("overview.tun.service_tun_enabled_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                commands.notify_core_error(&err);
                            }
                        }
                    })
                    .detach();
            },
        );
        self.shell_handle.open_confirm(spec, window, cx);
    }
}
