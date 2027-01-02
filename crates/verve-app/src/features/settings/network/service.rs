use crate::features::settings::{
    Field, SettingsView, editorial_list_section, setting_content_item, setting_switch_tile,
    tonal_banner,
};
use crate::shell::ConfirmDialogSpec;
use crate::shell::nav::symbol_icon;
use gpui::{Context, InteractiveElement, IntoElement, ParentElement, Styled, Window, div, px};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt as _;
use gpui_material::{Button, ControlSize, ListSection, SemanticTone};
use gpui_material_symbols::Symbol;
use verve_core::{
    RuntimeSlice, ServiceBusyAction, ServiceControlAction, ServiceDriftReason, ServiceErrorKind,
    ServiceStatus, SettingsSlice,
};
use verve_ui_kit::{KernelHealthState, TonalPill, TonalPillTone, theme_tokens};

/// Resolves the [`KernelHealthState`] and localized pill label for a [`ServiceStatus`].
fn service_status_badge(
    status: &ServiceStatus,
    service_mode_enabled: bool,
    service_needs_repair: bool,
) -> (KernelHealthState, String) {
    if service_needs_repair {
        return (
            KernelHealthState::Fault,
            rust_i18n::t!("settings.service.status_needs_repair").into_owned(),
        );
    }
    match status {
        ServiceStatus::Available {
            running_pid: Some(pid),
        } => (
            KernelHealthState::Running,
            rust_i18n::t!("settings.service.status_available_pid", pid = pid).into_owned(),
        ),
        ServiceStatus::Available { running_pid: None } => (
            KernelHealthState::Running,
            rust_i18n::t!("settings.service.status_available").into_owned(),
        ),
        ServiceStatus::Unavailable { reason } => {
            let state = if service_mode_enabled && reason.is_some() {
                KernelHealthState::Fault
            } else {
                KernelHealthState::Stopped
            };
            (
                state,
                rust_i18n::t!("settings.service.status_unavailable").into_owned(),
            )
        }
        ServiceStatus::Unknown => (
            KernelHealthState::Stopped,
            rust_i18n::t!("settings.service.status_unknown").into_owned(),
        ),
    }
}

fn mismatched_service_version<'a>(
    service_version: Option<&'a str>,
    app_version: &str,
) -> Option<&'a str> {
    service_version
        .map(str::trim)
        .filter(|v| !v.is_empty() && *v != app_version)
}

fn service_repair_detail(runtime: &RuntimeSlice) -> String {
    if let Some(reason) = runtime.service_drift_reason {
        if reason == ServiceDriftReason::VersionMismatch {
            let app_version = env!("CARGO_PKG_VERSION");
            if let Some(service_version) =
                mismatched_service_version(runtime.service_version.as_deref(), app_version)
            {
                let service_ver = service_version.trim_start_matches(['v', 'V']);
                let app_ver = app_version.trim_start_matches(['v', 'V']);
                return rust_i18n::t!(
                    "settings.service.repair_reason_version_mismatch",
                    service_version = service_ver,
                    app_version = app_ver,
                )
                .into_owned();
            }
        }
        return crate::i18n::localize_service_drift_reason(reason);
    }
    if runtime.service_error_kind == Some(ServiceErrorKind::Unauthorized) {
        return rust_i18n::t!("settings.service.repair_reason_auth").into_owned();
    }
    if let ServiceStatus::Unavailable { reason: Some(msg) } = &runtime.service_status {
        let trimmed = msg.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    match runtime.service_error_kind {
        Some(ServiceErrorKind::UnsupportedVersion) => {
            let app_version = env!("CARGO_PKG_VERSION");
            if let Some(service_version) =
                mismatched_service_version(runtime.service_version.as_deref(), app_version)
            {
                let service_ver = service_version.trim_start_matches(['v', 'V']);
                let app_ver = app_version.trim_start_matches(['v', 'V']);
                rust_i18n::t!(
                    "settings.service.repair_reason_version_mismatch",
                    service_version = service_ver,
                    app_version = app_ver,
                )
                .into_owned()
            } else {
                rust_i18n::t!("settings.service.repair_reason_version").into_owned()
            }
        }
        Some(ServiceErrorKind::UntrustedBinary) => {
            rust_i18n::t!("settings.service.repair_reason_binary").into_owned()
        }
        Some(ServiceErrorKind::Unauthorized) => {
            rust_i18n::t!("settings.service.repair_reason_auth").into_owned()
        }
        _ => rust_i18n::t!("settings.service.repair_reason_generic").into_owned(),
    }
}

impl SettingsView {
    /// Toggles privileged service mode with an in-flight guard and truthful error reporting.
    pub fn trigger_set_service_mode(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.network.is_service_busy() {
            return false;
        }
        self.network.service_mode_toggling = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_set_service_mode(enabled).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.network.service_mode_toggling = false;
                        if let Err(err) = res {
                            this.commands.notify_core_error(&err);
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Probes `verve-service` status asynchronously with an in-flight guard.
    pub fn trigger_service_check(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.network.is_service_busy() {
            return false;
        }
        self.network.service_checking = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_service_action(ServiceControlAction::CheckStatus)
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.network.service_checking = false;
                        match res {
                            Ok(_) => {
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.service.status_checked_toast")
                                        .into_owned(),
                                );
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

    /// Installs or repairs `verve-service` asynchronously with an in-flight guard.
    pub fn trigger_service_install(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.network.is_service_busy() {
            return false;
        }
        let was_repair = self.store.read(cx).runtime().service_needs_repair;
        self.network.service_installing = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_service_action(ServiceControlAction::Install)
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.network.service_installing = false;
                        match res {
                            Ok(_) => {
                                let toast_key = if was_repair {
                                    "settings.service.repaired_toast"
                                } else {
                                    "settings.service.installed_toast"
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

    /// Uninstalls `verve-service` asynchronously with an in-flight guard.
    pub fn trigger_service_uninstall(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.network.is_service_busy() {
            return false;
        }
        self.network.service_uninstalling = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_service_action(ServiceControlAction::Uninstall)
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.network.service_uninstalling = false;
                        match res {
                            Ok(_) => {
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.service.uninstalled_toast")
                                        .into_owned(),
                                );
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

    /// Opens the destructive confirmation dialog before uninstalling `verve-service`.
    pub fn request_service_uninstall(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.network.is_service_busy() {
            return;
        }
        let weak = cx.weak_entity();
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!("settings.service.uninstall_confirm_title").into_owned(),
            rust_i18n::t!("settings.service.uninstall_confirm_desc").into_owned(),
            rust_i18n::t!("settings.service.uninstall").into_owned(),
            move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.trigger_service_uninstall(window, cx);
                });
            },
        )
        .destructive(true);
        self.shell.open_confirm(spec, window, cx);
    }

    pub(super) fn render_service_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let local = &settings.local;
        let runtime = self.store.read(cx).runtime().clone();
        let service_status = &runtime.service_status;
        let needs_repair = runtime.service_needs_repair;
        let service_busy = self.network.is_service_busy() || runtime.service_busy.is_some();

        let (health_state, health_label) =
            service_status_badge(service_status, local.service_mode_enabled, needs_repair);
        let status_tone = match health_state {
            KernelHealthState::Running => TonalPillTone::Success,
            KernelHealthState::Starting => TonalPillTone::Warning,
            KernelHealthState::Fault => TonalPillTone::Error,
            KernelHealthState::Stopped => TonalPillTone::Neutral,
        };
        let status_pill = TonalPill::new(health_label)
            .tone(status_tone)
            .leading_dot(true)
            .into_any_element();

        let unavailable_reason = match service_status {
            ServiceStatus::Unavailable { reason: Some(msg) } if !msg.trim().is_empty() => {
                Some(msg.clone())
            }
            _ => None,
        };

        let mode_view = cx.weak_entity();
        let service_mode_row = setting_switch_tile(
            "settings-service-mode",
            rust_i18n::t!("settings.machine.service_mode").into_owned(),
            local.service_mode_enabled,
            service_busy,
            &tokens,
            move |enabled, window, cx| {
                let _ = mode_view.update(cx, |this, cx| {
                    this.trigger_set_service_mode(enabled, window, cx);
                });
            },
        );

        let check_view = cx.weak_entity();
        let check_busy = self.network.service_checking
            || matches!(runtime.service_busy, Some(ServiceBusyAction::Checking));
        let check_btn = Button::tonal(
            "settings-service-check",
            rust_i18n::t!("settings.service.check_status").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::REFRESH))
        .loading(check_busy)
        .disabled(service_busy && !check_busy)
        .on_activate(move |window, cx| {
            let _ = check_view.update(cx, |this, cx| {
                this.trigger_service_check(window, cx);
            });
        });

        let install_view = cx.weak_entity();
        let install_label = if needs_repair {
            rust_i18n::t!("settings.service.repair").into_owned()
        } else {
            rust_i18n::t!("settings.service.install").into_owned()
        };
        let install_busy = self.network.service_installing
            || matches!(runtime.service_busy, Some(ServiceBusyAction::Installing));
        let install_icon = if needs_repair {
            symbol_icon(Symbol::BUILD)
        } else {
            symbol_icon(Symbol::DOWNLOAD)
        };
        let install_btn = if needs_repair {
            Button::filled("settings-service-install", install_label).tone(SemanticTone::Danger)
        } else {
            Button::filled("settings-service-install", install_label)
        }
        .size(ControlSize::Small)
        .leading_icon(install_icon)
        .loading(install_busy)
        .disabled(service_busy && !install_busy)
        .on_activate(move |window, cx| {
            let _ = install_view.update(cx, |this, cx| {
                this.trigger_service_install(window, cx);
            });
        });

        let uninstall_view = cx.weak_entity();
        let uninstall_busy = self.network.service_uninstalling
            || matches!(runtime.service_busy, Some(ServiceBusyAction::Uninstalling));
        let uninstall_btn = Button::tonal(
            "settings-service-uninstall",
            rust_i18n::t!("settings.service.uninstall").into_owned(),
        )
        .size(ControlSize::Small)
        .tone(SemanticTone::Danger)
        .leading_icon(symbol_icon(Symbol::DELETE))
        .loading(uninstall_busy)
        .disabled(service_busy && !uninstall_busy)
        .on_activate(move |window, cx| {
            let _ = uninstall_view.update(cx, |this, cx| {
                this.request_service_uninstall(window, cx);
            });
        });

        let mut section = ListSection::segmented("settings-service-list")
            .item(self.target_switch(Field::ServiceMode, service_mode_row));

        let mismatched_version = mismatched_service_version(
            runtime.service_version.as_deref(),
            env!("CARGO_PKG_VERSION"),
        );
        if mismatched_version.is_some()
            || runtime.service_restart_count > 0
            || runtime.service_supports_staging
        {
            let mut pills = div()
                .id("settings-service-metadata")
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0));
            if let Some(version) = mismatched_version {
                let version_pill = div().id("settings-service-version-pill").child(
                    TonalPill::new(format!(
                        "{} {version}",
                        rust_i18n::t!("settings.service.version_label")
                    ))
                    .tone(TonalPillTone::Error),
                );
                #[cfg(any(test, feature = "test-support"))]
                let version_pill = version_pill.test_support();
                pills = pills.child(version_pill);
            }
            if runtime.service_supports_staging {
                pills = pills.child(
                    TonalPill::new(
                        rust_i18n::t!("settings.service.staging_supported").into_owned(),
                    )
                    .tone(TonalPillTone::Secondary),
                );
            }
            if runtime.service_restart_count > 0 {
                pills = pills.child(
                    TonalPill::new(format!(
                        "{} {}",
                        rust_i18n::t!("settings.service.restarts_label"),
                        runtime.service_restart_count
                    ))
                    .tone(TonalPillTone::Warning),
                );
            }
            section = section.item(setting_content_item(
                "settings-service-metadata-row",
                rust_i18n::t!("settings.service.title").into_owned(),
                pills,
                &tokens,
            ));
        }

        if needs_repair {
            section = section.item(setting_content_item(
                "settings-service-repair-row",
                rust_i18n::t!("settings.service.repair_banner_title").into_owned(),
                tonal_banner(
                    "settings-service-repair-banner",
                    service_repair_detail(&runtime),
                    SemanticTone::Danger,
                )
                .title(rust_i18n::t!("settings.service.repair_banner_title").into_owned())
                .icon(symbol_icon(Symbol::BUILD)),
                &tokens,
            ));
        } else if let Some(reason) = unavailable_reason {
            section = section.item(setting_content_item(
                "settings-service-unavailable-row",
                rust_i18n::t!("settings.service.unavailable_reason_title").into_owned(),
                tonal_banner(
                    "settings-service-unavailable-detail",
                    reason,
                    SemanticTone::Warning,
                )
                .title(rust_i18n::t!("settings.service.unavailable_reason_title").into_owned())
                .icon(symbol_icon(Symbol::SHIELD)),
                &tokens,
            ));
        }

        if let Some(exit_reason) = self.visible_service_last_exit_reason(&runtime) {
            let dismiss_view = cx.weak_entity();
            section = section.item(setting_content_item(
                "settings-service-last-exit-row",
                rust_i18n::t!("settings.service.last_exit_reason_title").into_owned(),
                tonal_banner(
                    "settings-service-last-exit-reason",
                    exit_reason,
                    SemanticTone::Warning,
                )
                .title(rust_i18n::t!("settings.service.last_exit_reason_title").into_owned())
                .icon(symbol_icon(Symbol::WARNING))
                .dismiss_label(rust_i18n::t!("settings.service.dismiss_last_exit").into_owned())
                .on_dismiss(move |_, cx| {
                    let _ = dismiss_view.update(cx, |this, cx| {
                        this.dismiss_service_last_exit_reason(cx);
                    });
                }),
                &tokens,
            ));
        }

        section = section.item(setting_content_item(
            "settings-service-actions-row",
            rust_i18n::t!("settings.service.title").into_owned(),
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(check_btn)
                .child(install_btn)
                .child(uninstall_btn),
            &tokens,
        ));

        editorial_list_section(
            rust_i18n::t!("settings.service.title").into_owned(),
            Some(status_pill),
            section,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_service_status_variants_to_health_states() {
        let (state, _) = service_status_badge(&ServiceStatus::Unknown, false, false);
        assert_eq!(state, KernelHealthState::Stopped);

        let (state, _) = service_status_badge(
            &ServiceStatus::Available {
                running_pid: Some(4242),
            },
            true,
            false,
        );
        assert_eq!(state, KernelHealthState::Running);

        let (state, _) = service_status_badge(
            &ServiceStatus::Available { running_pid: None },
            false,
            false,
        );
        assert_eq!(state, KernelHealthState::Running);

        let (state, _) = service_status_badge(
            &ServiceStatus::Unavailable {
                reason: Some("pipe not found".into()),
            },
            true,
            false,
        );
        assert_eq!(state, KernelHealthState::Fault);

        let (state, _) = service_status_badge(
            &ServiceStatus::Unavailable {
                reason: Some("pipe not found".into()),
            },
            false,
            false,
        );
        assert_eq!(state, KernelHealthState::Stopped);

        let (state, _) = service_status_badge(
            &ServiceStatus::Unavailable {
                reason: Some("protocol version mismatch".into()),
            },
            false,
            true,
        );
        assert_eq!(state, KernelHealthState::Fault);
    }

    #[test]
    fn hides_matching_service_version_and_surfaces_mismatch() {
        assert_eq!(mismatched_service_version(None, "0.5.1"), None);
        assert_eq!(mismatched_service_version(Some(""), "0.5.1"), None);
        assert_eq!(mismatched_service_version(Some("   "), "0.5.1"), None);
        assert_eq!(mismatched_service_version(Some("0.5.1"), "0.5.1"), None);
        assert_eq!(mismatched_service_version(Some(" 0.5.1 "), "0.5.1"), None);
        assert_eq!(
            mismatched_service_version(Some("0.5.0"), "0.5.1"),
            Some("0.5.0")
        );
    }

    #[test]
    fn service_repair_detail_includes_versions_on_mismatch() {
        let mut runtime = RuntimeSlice {
            service_status: ServiceStatus::Available {
                running_pid: Some(1234),
            },
            service_version: Some("0.4.9".into()),
            service_needs_repair: true,
            service_error_kind: Some(ServiceErrorKind::UnsupportedVersion),
            ..Default::default()
        };

        let detail = service_repair_detail(&runtime);
        let expected_app_ver = format!("v{}", env!("CARGO_PKG_VERSION"));
        assert!(
            detail.contains("v0.4.9") && detail.contains(&expected_app_ver),
            "expected repair detail to contain both mismatched versions, got: {detail}"
        );

        runtime.service_version = None;
        let fallback = service_repair_detail(&runtime);
        assert!(
            !fallback.contains("%{") && !fallback.is_empty(),
            "expected clean fallback repair detail without unresolved placeholders, got: {fallback}"
        );

        let auth_denied = RuntimeSlice {
            service_status: ServiceStatus::Unavailable {
                reason: Some("kernel I/O error: Access is denied. (os error 5)".into()),
            },
            service_needs_repair: true,
            service_error_kind: Some(ServiceErrorKind::Unauthorized),
            ..Default::default()
        };
        let auth_detail = service_repair_detail(&auth_denied);
        assert!(
            !auth_detail.contains("os error 5") && !auth_detail.is_empty(),
            "expected localized auth repair guidance instead of raw OS error, got: {auth_detail}"
        );

        // Verify all 5 typed ServiceDriftReason variants render non-empty distinct guidance.
        let mut seen = std::collections::HashSet::new();
        for reason in [
            ServiceDriftReason::VersionMismatch,
            ServiceDriftReason::BinaryOutsideTrustedDirs,
            ServiceDriftReason::UnpinnedUserWritableBinary,
            ServiceDriftReason::KernelDigestChanged,
            ServiceDriftReason::OwnerSidMismatch,
        ] {
            let drifted = RuntimeSlice {
                service_status: ServiceStatus::Available { running_pid: None },
                service_needs_repair: true,
                service_drift_reason: Some(reason),
                ..Default::default()
            };
            let msg = service_repair_detail(&drifted);
            assert!(
                !msg.is_empty() && !msg.contains("%{"),
                "unexpected drift detail for {reason:?}: {msg}"
            );
            assert!(
                seen.insert(msg.clone()),
                "drift detail for {reason:?} should be distinct: {msg}"
            );
        }
    }
}
