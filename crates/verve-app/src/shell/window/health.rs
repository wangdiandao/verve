//! Runtime snapshot projections shared by the title bar and feature views.

use verve_core::{GeoDataState, KernelRecoveryState, RuntimeFaultCode, RuntimeSlice};
use verve_ui_kit::KernelHealthState;

/// Returns `true` when Service Mode is enabled but `verve-service` is currently unreachable or
/// timed out (so restarting the kernel alone cannot recover until the service is installed/started).
#[must_use]
pub fn service_unavailable_in_service_mode(
    runtime: &RuntimeSlice,
    service_mode_enabled: bool,
) -> bool {
    runtime.is_service_unavailable_in_service_mode(service_mode_enabled)
}

/// Resolves the top-bar kernel health indicator state and label, including automatic crash
/// recovery, backend lifecycle transitions, and the first-start geo database download.
#[must_use]
pub fn resolve_health_indicator(runtime: &RuntimeSlice) -> (KernelHealthState, String) {
    resolve_health_indicator_for_mode(runtime, false)
}

/// Resolves the top-bar kernel health indicator state and label with full Service Mode awareness.
#[must_use]
pub fn resolve_health_indicator_for_mode(
    runtime: &RuntimeSlice,
    service_mode_enabled: bool,
) -> (KernelHealthState, String) {
    if runtime.kernel_running {
        return (
            KernelHealthState::Running,
            rust_i18n::t!("shell.health.running").into_owned(),
        );
    }
    if runtime.kernel_transition.is_busy() {
        return (
            KernelHealthState::Starting,
            rust_i18n::t!("shell.health.starting").into_owned(),
        );
    }
    if let KernelRecoveryState::Restarting {
        attempt,
        max_attempts,
        ..
    } = runtime.kernel_recovery
    {
        return (
            KernelHealthState::Starting,
            rust_i18n::t!(
                "shell.health.restarting",
                attempt = attempt,
                max = max_attempts
            )
            .into_owned(),
        );
    }
    if let Some(percent) = runtime.geo_data.progress_percent() {
        return (
            KernelHealthState::Starting,
            rust_i18n::t!("shell.health.geo_downloading", percent = percent).into_owned(),
        );
    }
    if let Some(fault) = runtime.active_fault(service_mode_enabled) {
        return match fault.code {
            RuntimeFaultCode::ServiceNeedsRepair { .. }
            | RuntimeFaultCode::ServiceUnavailable { .. } => (
                KernelHealthState::Fault,
                rust_i18n::t!("shell.health.repair_needed").into_owned(),
            ),
            RuntimeFaultCode::GeoDataFailed => (
                KernelHealthState::Fault,
                rust_i18n::t!("shell.health.geo_failed").into_owned(),
            ),
            _ => (
                KernelHealthState::Fault,
                rust_i18n::t!("shell.health.fault").into_owned(),
            ),
        };
    }
    (
        KernelHealthState::Stopped,
        rust_i18n::t!("shell.health.stopped").into_owned(),
    )
}

/// Resolves the human-readable alert message for the highest-priority active [`verve_core::RuntimeFault`].
#[must_use]
pub fn resolve_runtime_alert_message_for_mode(
    runtime: &RuntimeSlice,
    service_mode_enabled: bool,
) -> Option<String> {
    runtime
        .active_fault(service_mode_enabled)
        .map(|fault| crate::i18n::localize_runtime_fault(&fault))
}

/// Resolves the human-readable alert message for [`RuntimeSlice::active_fault`] in Direct Mode.
#[must_use]
pub fn resolve_runtime_alert_message(runtime: &RuntimeSlice) -> Option<String> {
    resolve_runtime_alert_message_for_mode(runtime, false)
}

/// Resolves the tooltip text attached to the top-bar kernel status split button, including any
/// active runtime fault, previous-revision fallback notice, or kernel version.
#[must_use]
pub fn resolve_health_tooltip(runtime: &RuntimeSlice) -> Option<String> {
    resolve_health_tooltip_for_mode(runtime, false)
}

/// Resolves the tooltip text attached to the top-bar kernel status split button with Service Mode
/// awareness.
#[must_use]
pub fn resolve_health_tooltip_for_mode(
    runtime: &RuntimeSlice,
    service_mode_enabled: bool,
) -> Option<String> {
    let geo_failure = match &runtime.geo_data {
        GeoDataState::Failed { message } if !runtime.kernel_running => Some(message.clone()),
        _ => None,
    };
    let previous_revision = runtime
        .running_previous_revision
        .as_deref()
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map(|reason| {
            rust_i18n::t!("shell.health.previous_revision_tooltip", reason = reason).into_owned()
        });
    let primary =
        resolve_runtime_alert_message_for_mode(runtime, service_mode_enabled).or(geo_failure);
    match (primary, previous_revision) {
        (Some(msg), Some(prev)) => Some(format!("{msg}\n{prev}")),
        (Some(msg), None) => Some(msg),
        (None, Some(prev)) => Some(prev),
        (None, None) => runtime
            .kernel_version
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned),
    }
}
