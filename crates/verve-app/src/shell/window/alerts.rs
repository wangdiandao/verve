//! Runtime fault dismissal and recovery controls.

use super::{AppShell, TopbarKernelAction};
use crate::features::settings::SettingsCategory;
use crate::shell::nav::{RouteId, symbol_icon};
use gpui::{AnyElement, App, Context, IntoElement, ParentElement, Styled, Window, div, px};
use gpui_material::theme::CornerShape;
use gpui_material::{Banner, BannerColors, Button, ControlSize, SemanticTone};
use gpui_material_symbols::Symbol;
use verve_core::{RecoveryAction, RuntimeFault, RuntimeFaultCode, RuntimeSlice};
use verve_ui_kit::ThemeTokens;

impl AppShell {
    pub(super) fn sync_dismissed_fault(&mut self, cx: &App) {
        let current = self.current_fault(cx);
        if self.dismissed_alert_fault != current {
            self.dismissed_alert_fault = None;
        }
    }

    fn current_fault(&self, cx: &App) -> Option<RuntimeFault> {
        let store = self.store.read(cx);
        store
            .runtime()
            .active_fault(store.settings().local.service_mode_enabled)
    }

    /// Returns the currently visible runtime alert message (when an active [`RuntimeFault`] is
    /// present and has not been dismissed for this fault state).
    #[must_use]
    pub fn active_runtime_alert_message(&self, cx: &App) -> Option<String> {
        let fault = self.current_fault(cx)?;
        if self.dismissed_alert_fault.as_ref() == Some(&fault) {
            return None;
        }
        Some(crate::i18n::localize_runtime_fault(&fault))
    }

    /// Dismisses the currently displayed runtime alert banner until a new fault state arrives.
    pub fn dismiss_runtime_alert(&mut self, cx: &mut Context<Self>) {
        self.dismissed_alert_fault = self.current_fault(cx);
        cx.notify();
    }

    pub(super) fn render_runtime_alert_banner(
        &self,
        window: &Window,
        runtime: &RuntimeSlice,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let service_mode_enabled = self.store.read(cx).settings().local.service_mode_enabled;
        let fault = runtime.active_fault(service_mode_enabled)?;
        if self.dismissed_alert_fault.as_ref() == Some(&fault) {
            return None;
        }
        let message = crate::i18n::localize_runtime_fault(&fault);
        let title = crate::i18n::localize_runtime_fault_title(&fault);
        let is_service_fault = matches!(
            fault.code,
            RuntimeFaultCode::ServiceNeedsRepair { .. }
                | RuntimeFaultCode::ServiceUnavailable { .. }
        );
        let icon = if is_service_fault {
            symbol_icon(Symbol::BUILD)
        } else {
            symbol_icon(Symbol::ERROR)
        };
        let action_busy = self.alert_action_busy
            || runtime.kernel_transition.is_busy()
            || runtime.service_busy.is_some();

        let primary_action = fault.primary_action.unwrap_or(if is_service_fault {
            RecoveryAction::RepairService
        } else {
            RecoveryAction::RestartKernel
        });
        let primary_btn = self.build_recovery_action_button(primary_action, true, action_busy, cx);
        let secondary_btn = fault
            .secondary_action
            .map(|action| self.build_recovery_action_button(action, false, action_busy, cx));

        let dismiss_weak = cx.weak_entity();
        let banner = Banner::new("shell-runtime-alert-banner", message)
            .title(title)
            .tone(SemanticTone::Danger)
            .shape(CornerShape::Radii([20.0; 4]))
            .colors(BannerColors {
                container: Some(tokens.error_container),
                title: Some(tokens.on_error_container),
                message: Some(tokens.on_error_container),
                icon: Some(tokens.error),
                border: Some(gpui::transparent_black()),
                dismiss: Some(tokens.on_error_container),
            })
            .icon(icon)
            .actions_content(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(primary_btn)
                    .children(secondary_btn),
            )
            .dismiss_label(rust_i18n::t!("shell.runtime_alert.dismiss").into_owned())
            .on_dismiss(move |_, cx| {
                let _ = dismiss_weak.update(cx, |shell, cx| {
                    shell.dismiss_runtime_alert(cx);
                });
            });

        let layout = verve_ui_kit::PageLayout::current(window, cx);
        let layout = match self.active_route() {
            RouteId::Proxies | RouteId::Activity => layout.wide(),
            _ => layout,
        };
        Some(
            layout
                .column()
                .flex_none()
                .pt(px(8.0))
                .child(banner)
                .into_any_element(),
        )
    }

    fn build_recovery_action_button(
        &self,
        action: RecoveryAction,
        primary: bool,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let label = crate::i18n::localize_recovery_action(action);
        let id = match action {
            RecoveryAction::RepairService => "shell-alert-repair-service",
            RecoveryAction::SwitchToDirectMode => "shell-alert-switch-direct",
            RecoveryAction::RestartKernel => "shell-alert-restart-kernel",
            RecoveryAction::StartKernel => "shell-alert-start-kernel",
            RecoveryAction::OpenServiceSettings
            | RecoveryAction::OpenKernelSettings
            | RecoveryAction::OpenNetworkSettings => "shell-alert-open-settings",
            RecoveryAction::OpenProfiles => "shell-alert-open-profiles",
        };
        let mut btn = if primary {
            Button::filled(id, label)
        } else {
            Button::text(id, label)
        }
        .size(ControlSize::Small)
        .tone(SemanticTone::Danger);

        match action {
            RecoveryAction::RepairService => {
                btn = btn.leading_icon(symbol_icon(Symbol::BUILD)).loading(busy);
            }
            RecoveryAction::SwitchToDirectMode => {
                btn = btn
                    .leading_icon(symbol_icon(Symbol::SWAP_HORIZ))
                    .loading(busy);
            }
            RecoveryAction::RestartKernel => {
                btn = btn
                    .leading_icon(symbol_icon(Symbol::RESTART_ALT))
                    .loading(busy);
            }
            RecoveryAction::StartKernel => {
                btn = btn
                    .leading_icon(symbol_icon(Symbol::PLAY_ARROW))
                    .loading(busy);
            }
            RecoveryAction::OpenServiceSettings
            | RecoveryAction::OpenKernelSettings
            | RecoveryAction::OpenNetworkSettings
            | RecoveryAction::OpenProfiles => {
                btn = btn.disabled(busy);
            }
        }

        let weak = cx.weak_entity();
        btn.on_activate(move |window, cx| {
            let _ = weak.update(cx, |shell, cx| match action {
                RecoveryAction::RepairService => {
                    shell.trigger_alert_repair_service(window, cx);
                }
                RecoveryAction::SwitchToDirectMode => {
                    shell.trigger_alert_switch_to_direct_mode(window, cx);
                }
                RecoveryAction::RestartKernel => {
                    shell.trigger_alert_restart_kernel(window, cx);
                }
                RecoveryAction::StartKernel => {
                    shell.trigger_topbar_kernel_action(TopbarKernelAction::Start, window, cx);
                }
                RecoveryAction::OpenServiceSettings | RecoveryAction::OpenNetworkSettings => {
                    shell.navigate_to_settings_category(SettingsCategory::Network, window, cx);
                }
                RecoveryAction::OpenKernelSettings => {
                    shell.navigate_to_settings_category(SettingsCategory::Kernel, window, cx);
                }
                RecoveryAction::OpenProfiles => {
                    shell.navigate(RouteId::Profiles, window, cx);
                }
            });
        })
    }
}
