//! Localized formatting for user-facing domain errors in `verve-app`.
//!
//! Keeps lower-level headless crates (`verve-core`, `verve-kernel`, `verve-config`, `verve-sync`,
//! `verve-sys`) language-neutral for logs, tests, and diagnostics while presenting actionable
//! messages in the active desktop UI locale (`zh-CN` / `en-US`) and preserving raw technical
//! details where troubleshooting requires them.

use verve_core::config::ConfigError;
use verve_core::kernel::{KernelError, ServiceErrorKind};
use verve_core::sync::SyncError;
use verve_core::sys::SysError;
use verve_core::{
    CoreError, RecoveryAction, RuntimeFault, RuntimeFaultCode, ServiceDriftReason,
    TunUnavailableReason,
};

/// Formats a [`CoreError`] into a localized user-facing message for toasts, banners, and sheets.
///
/// Actionable domain errors (such as missing active profile, missing Mihomo binary, TUN privilege
/// requirements, kernel not running, or wrong backup passphrase) render full localized guidance,
/// while lower-level failures localize the outer summary and keep raw diagnostic details intact.
#[must_use]
pub fn localize_core_error(err: &CoreError) -> String {
    match err {
        CoreError::Config(inner) => localize_config_error(inner),
        CoreError::Compile(diag) => {
            rust_i18n::t!("errors.core.compile", detail = diag.to_string()).into_owned()
        }
        CoreError::Kernel(inner) => localize_kernel_error(inner),
        CoreError::Sys(inner) => localize_sys_error(inner),
        CoreError::Sync(inner) => localize_sync_error(inner),
        CoreError::UpdateCheck(detail) => {
            rust_i18n::t!("errors.core.update_check", detail = detail.as_str()).into_owned()
        }
        CoreError::ExitIp(detail) => {
            rust_i18n::t!("errors.core.exit_ip", detail = detail.as_str()).into_owned()
        }
        CoreError::Diagnostics(detail) => {
            rust_i18n::t!("errors.core.diagnostics", detail = detail.as_str()).into_owned()
        }
        CoreError::ProfileNotFound(id) => {
            rust_i18n::t!("errors.core.profile_not_found", id = id.as_str()).into_owned()
        }
        CoreError::NoActiveProfile => rust_i18n::t!("errors.core.no_active_profile").into_owned(),
        CoreError::KernelBinaryNotFound => {
            rust_i18n::t!("errors.core.kernel_binary_not_found").into_owned()
        }
        CoreError::Subscription(detail) => {
            rust_i18n::t!("errors.core.subscription", detail = detail.as_str()).into_owned()
        }
        CoreError::DuplicateSubscription { name, .. } => {
            rust_i18n::t!("errors.core.duplicate_subscription", name = name.as_str()).into_owned()
        }
        CoreError::GeoData(detail) => {
            rust_i18n::t!("errors.core.geo_data", detail = detail.as_str()).into_owned()
        }
        CoreError::KernelCheckExpired => {
            rust_i18n::t!("settings.kernel.compat_expired").into_owned()
        }
        CoreError::PreviewExpired => rust_i18n::t!("profiles.preview.stale").into_owned(),
        CoreError::InboundReviewChanged => rust_i18n::t!("profiles.inbounds.changed").into_owned(),
        CoreError::InvalidInput(detail) => {
            rust_i18n::t!("errors.core.invalid_input", detail = detail.as_str()).into_owned()
        }
        CoreError::PortInUse { port, detail } => rust_i18n::t!(
            "errors.core.port_in_use",
            port = port,
            detail = detail.as_str()
        )
        .into_owned(),
        CoreError::ServiceUnavailable { kind, detail } => {
            localize_service_error(*kind, Some(detail.as_str()))
        }
        CoreError::TunUnavailable(reason) => localize_tun_unavailable(*reason),
        CoreError::ChannelClosed => rust_i18n::t!("errors.core.channel_closed").into_owned(),
    }
}

/// Formats a [`TunUnavailableReason`] into actionable guidance in the active UI locale.
#[must_use]
pub fn localize_tun_unavailable(reason: TunUnavailableReason) -> String {
    match reason {
        TunUnavailableReason::InsufficientPrivileges => {
            rust_i18n::t!("errors.tun.insufficient_privileges").into_owned()
        }
        TunUnavailableReason::DeviceCreationFailed => {
            rust_i18n::t!("errors.tun.device_creation_failed").into_owned()
        }
        TunUnavailableReason::ServiceNotInstalled => {
            rust_i18n::t!("errors.tun.service_not_installed").into_owned()
        }
        TunUnavailableReason::ServiceNeedsRepair => {
            rust_i18n::t!("errors.tun.service_needs_repair").into_owned()
        }
    }
}

/// Formats a typed [`ServiceDriftReason`] into actionable repair guidance in the active UI locale.
#[must_use]
pub fn localize_service_drift_reason(reason: ServiceDriftReason) -> String {
    match reason {
        ServiceDriftReason::VersionMismatch => {
            rust_i18n::t!("settings.service.repair_reason_version").into_owned()
        }
        ServiceDriftReason::BinaryOutsideTrustedDirs => {
            rust_i18n::t!("settings.service.drift_binary_outside_trusted_dirs").into_owned()
        }
        ServiceDriftReason::UnpinnedUserWritableBinary => {
            rust_i18n::t!("settings.service.drift_unpinned_user_writable_binary").into_owned()
        }
        ServiceDriftReason::KernelDigestChanged => {
            rust_i18n::t!("settings.service.drift_kernel_digest_changed").into_owned()
        }
        ServiceDriftReason::OwnerSidMismatch => {
            rust_i18n::t!("settings.service.repair_reason_auth").into_owned()
        }
    }
}

/// Formats a [`KernelError`] into a localized user-facing message.
#[must_use]
pub fn localize_kernel_error(err: &KernelError) -> String {
    match err {
        KernelError::NotRunning => rust_i18n::t!("errors.kernel.not_running").into_owned(),
        KernelError::AlreadyRunning { pid } => {
            rust_i18n::t!("errors.kernel.already_running", pid = pid).into_owned()
        }
        KernelError::ServiceUnavailable => {
            rust_i18n::t!("errors.kernel.service_unavailable").into_owned()
        }
        KernelError::ServiceIpc { kind, message } => {
            localize_service_error(*kind, Some(message.as_str()))
        }
        KernelError::Timeout => rust_i18n::t!("errors.kernel.timeout").into_owned(),
        KernelError::ProcessSpawn(io) => {
            rust_i18n::t!("errors.kernel.process_spawn", detail = io.to_string()).into_owned()
        }
        KernelError::ValidationFailed(diags) => {
            if let [single] = diags.as_slice() {
                rust_i18n::t!(
                    "errors.kernel.validation_failed_single",
                    detail = single.message.as_str()
                )
                .into_owned()
            } else {
                rust_i18n::t!("errors.kernel.validation_failed_many", count = diags.len())
                    .into_owned()
            }
        }
        KernelError::ControlEndpoint(detail) => {
            rust_i18n::t!("errors.kernel.control_endpoint", detail = detail.as_str()).into_owned()
        }
        KernelError::Protocol(detail) => {
            rust_i18n::t!("errors.kernel.protocol", detail = detail.as_str()).into_owned()
        }
        KernelError::Io(io) => {
            rust_i18n::t!("errors.kernel.io", detail = io.to_string()).into_owned()
        }
        KernelError::Unsupported(op) => {
            rust_i18n::t!("errors.kernel.unsupported", detail = op).into_owned()
        }
    }
}

/// Classifies a redacted WebDAV/sync error string into a localized user-facing message.
#[must_use]
pub fn localize_webdav_sync_error(detail: &str) -> String {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("http 507")
        || lower.contains("507 insufficient storage")
        || lower.contains("storage quota exceeded")
        || lower.contains("storage is full")
    {
        return rust_i18n::t!("errors.sync.insufficient_storage", detail = detail).into_owned();
    }
    if lower.contains("http 401")
        || lower.contains("http 403")
        || lower.contains("authentication failed")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
    {
        return rust_i18n::t!("errors.sync.auth_failed", detail = detail).into_owned();
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return rust_i18n::t!("errors.sync.timeout", detail = detail).into_owned();
    }
    if lower.contains("certificate")
        || lower.contains("tls")
        || lower.contains("ssl")
        || lower.contains("handshake")
        || lower.contains("unknown issuer")
    {
        return rust_i18n::t!("errors.sync.tls_failed", detail = detail).into_owned();
    }
    rust_i18n::t!("errors.sync.backend", detail = detail).into_owned()
}

/// Formats a [`SyncError`] into a localized user-facing message.
#[must_use]
pub fn localize_sync_error(err: &SyncError) -> String {
    match err {
        SyncError::StaleRestore => rust_i18n::t!("settings.maintenance.review.stale").into_owned(),
        SyncError::InvalidPassphraseOrCorrupt(_) => {
            rust_i18n::t!("errors.sync.invalid_passphrase_or_corrupt").into_owned()
        }
        SyncError::NotFound(id) => {
            rust_i18n::t!("errors.sync.not_found", id = id.as_str()).into_owned()
        }
        SyncError::InvalidArchive(detail) => {
            rust_i18n::t!("errors.sync.invalid_archive", detail = detail.as_str()).into_owned()
        }
        SyncError::InvalidConfig(detail) => {
            rust_i18n::t!("errors.sync.invalid_config", detail = detail.as_str()).into_owned()
        }
        SyncError::InsufficientStorage(detail) => {
            rust_i18n::t!("errors.sync.insufficient_storage", detail = detail.as_str()).into_owned()
        }
        SyncError::Backend(detail) => localize_webdav_sync_error(detail),
        SyncError::Config(inner) => localize_config_error(inner),
        SyncError::Io(io) => rust_i18n::t!("errors.sync.io", detail = io.to_string()).into_owned(),
    }
}

/// Formats a [`ConfigError`] into a localized user-facing message.
#[must_use]
pub fn localize_config_error(err: &ConfigError) -> String {
    match err {
        ConfigError::UnsupportedSchemaVersion {
            domain,
            found,
            max_supported,
        } => rust_i18n::t!(
            "errors.config.unsupported_schema",
            domain = domain.to_string(),
            found = found,
            max = max_supported
        )
        .into_owned(),
        ConfigError::InvalidField { field, reason, .. } => rust_i18n::t!(
            "errors.config.invalid_field",
            field = field,
            detail = reason.as_str()
        )
        .into_owned(),
        ConfigError::Persist { path, source } => rust_i18n::t!(
            "errors.config.persist",
            path = path.display().to_string(),
            detail = source.to_string()
        )
        .into_owned(),
        ConfigError::TomlDeserialize(inner) => {
            rust_i18n::t!("errors.config.toml_deserialize", detail = inner.to_string()).into_owned()
        }
        ConfigError::TomlSerialize(inner) => {
            rust_i18n::t!("errors.config.toml_serialize", detail = inner.to_string()).into_owned()
        }
        ConfigError::Sqlite(inner) => {
            rust_i18n::t!("errors.config.sqlite", detail = inner.to_string()).into_owned()
        }
        ConfigError::Io(io) => {
            rust_i18n::t!("errors.config.io", detail = io.to_string()).into_owned()
        }
    }
}

/// Formats a [`SysError`] into a localized user-facing message.
#[must_use]
pub fn localize_sys_error(err: &SysError) -> String {
    match err {
        SysError::Unsupported(cap) => {
            rust_i18n::t!("errors.sys.unsupported", detail = cap).into_owned()
        }
        SysError::Proxy(detail) => {
            rust_i18n::t!("errors.sys.proxy", detail = detail.as_str()).into_owned()
        }
        SysError::SingleInstance(detail) => {
            rust_i18n::t!("errors.sys.single_instance", detail = detail.as_str()).into_owned()
        }
        SysError::AutoLaunch(detail) => {
            rust_i18n::t!("errors.sys.auto_launch", detail = detail.as_str()).into_owned()
        }
        SysError::Hotkey(detail) => {
            rust_i18n::t!("errors.sys.hotkey", detail = detail.as_str()).into_owned()
        }
        SysError::Tray(detail) => {
            rust_i18n::t!("errors.sys.tray", detail = detail.as_str()).into_owned()
        }
        SysError::ShellOpen(detail) => {
            rust_i18n::t!("errors.sys.shell_open", detail = detail.as_str()).into_owned()
        }
        SysError::Elevation(detail) => {
            rust_i18n::t!("errors.sys.elevation", detail = detail.as_str()).into_owned()
        }
        SysError::Json(inner) => {
            rust_i18n::t!("errors.sys.json", detail = inner.to_string()).into_owned()
        }
        SysError::Io(io) => rust_i18n::t!("errors.sys.io", detail = io.to_string()).into_owned(),
    }
}

/// Formats a [`ServiceErrorKind`] and optional technical detail into actionable guidance.
#[must_use]
pub fn localize_service_error(kind: ServiceErrorKind, detail: Option<&str>) -> String {
    let detail = detail.map(str::trim).filter(|s| !s.is_empty());
    match kind {
        ServiceErrorKind::Unauthorized => {
            rust_i18n::t!("settings.service.repair_reason_auth").into_owned()
        }
        ServiceErrorKind::UntrustedBinary => {
            rust_i18n::t!("settings.service.repair_reason_binary").into_owned()
        }
        ServiceErrorKind::UnsupportedVersion => {
            rust_i18n::t!("settings.service.repair_reason_version").into_owned()
        }
        ServiceErrorKind::Unreachable | ServiceErrorKind::Timeout => {
            rust_i18n::t!("shell.runtime_alert.service_unavailable_message").into_owned()
        }
        _ => match detail {
            Some(d) => rust_i18n::t!("errors.kernel.service_ipc", detail = d).into_owned(),
            None => rust_i18n::t!("errors.kernel.service_unavailable").into_owned(),
        },
    }
}

/// Formats a structured [`RuntimeFault`] into a localized user-facing alert message.
#[must_use]
pub fn localize_runtime_fault(fault: &RuntimeFault) -> String {
    let detail = fault
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match &fault.code {
        RuntimeFaultCode::ServiceNeedsRepair { kind, drift_reason } => {
            if let Some(reason) = drift_reason {
                return localize_service_drift_reason(*reason);
            }
            if *kind == ServiceErrorKind::Unauthorized {
                return rust_i18n::t!("settings.service.repair_reason_auth").into_owned();
            }
            if let Some(d) = detail {
                return localize_runtime_error_message(d);
            }
            match kind {
                ServiceErrorKind::UntrustedBinary => {
                    rust_i18n::t!("settings.service.repair_reason_binary").into_owned()
                }
                ServiceErrorKind::UnsupportedVersion => {
                    rust_i18n::t!("settings.service.repair_reason_version").into_owned()
                }
                _ => rust_i18n::t!("shell.runtime_alert.service_repair_fallback").into_owned(),
            }
        }
        RuntimeFaultCode::ServiceUnavailable { .. } => {
            rust_i18n::t!("shell.runtime_alert.service_unavailable_message").into_owned()
        }
        RuntimeFaultCode::NoActiveProfile => {
            rust_i18n::t!("errors.core.no_active_profile").into_owned()
        }
        RuntimeFaultCode::KernelBinaryNotFound => {
            rust_i18n::t!("errors.core.kernel_binary_not_found").into_owned()
        }
        RuntimeFaultCode::PortInUse { port } => rust_i18n::t!(
            "errors.core.port_in_use",
            port = port,
            detail = detail.unwrap_or("")
        )
        .into_owned(),
        RuntimeFaultCode::CompileFailed => {
            rust_i18n::t!("errors.core.compile", detail = detail.unwrap_or("")).into_owned()
        }
        RuntimeFaultCode::TunUnavailable { reason } => localize_tun_unavailable(*reason),
        RuntimeFaultCode::SystemProxyFailed => {
            rust_i18n::t!("errors.sys.proxy", detail = detail.unwrap_or("")).into_owned()
        }
        RuntimeFaultCode::GeoDataFailed => {
            rust_i18n::t!("errors.core.geo_data", detail = detail.unwrap_or("")).into_owned()
        }
        RuntimeFaultCode::KernelRecoveryRestarting { .. }
        | RuntimeFaultCode::KernelRecoveryGaveUp { .. }
        | RuntimeFaultCode::KernelFailed => detail
            .map(localize_runtime_error_message)
            .unwrap_or_else(|| {
                rust_i18n::t!("shell.runtime_alert.kernel_error_title").into_owned()
            }),
    }
}

/// Formats the localized banner title for a structured [`RuntimeFault`].
#[must_use]
pub fn localize_runtime_fault_title(fault: &RuntimeFault) -> String {
    match fault.code {
        RuntimeFaultCode::ServiceNeedsRepair { .. } => {
            rust_i18n::t!("shell.runtime_alert.service_repair_title").into_owned()
        }
        RuntimeFaultCode::ServiceUnavailable { .. } => {
            rust_i18n::t!("shell.runtime_alert.service_unavailable_title").into_owned()
        }
        RuntimeFaultCode::KernelRecoveryRestarting { .. } => {
            rust_i18n::t!("shell.runtime_alert.kernel_restarting_title").into_owned()
        }
        _ => rust_i18n::t!("shell.runtime_alert.kernel_error_title").into_owned(),
    }
}

/// Formats the localized button label for a [`RecoveryAction`].
#[must_use]
pub fn localize_recovery_action(action: RecoveryAction) -> String {
    match action {
        RecoveryAction::RepairService => {
            rust_i18n::t!("shell.runtime_alert.repair_service").into_owned()
        }
        RecoveryAction::SwitchToDirectMode => {
            rust_i18n::t!("shell.runtime_alert.switch_to_direct_mode").into_owned()
        }
        RecoveryAction::RestartKernel => {
            rust_i18n::t!("shell.runtime_alert.restart_kernel").into_owned()
        }
        RecoveryAction::StartKernel => {
            rust_i18n::t!("shell.runtime_alert.start_kernel").into_owned()
        }
        RecoveryAction::OpenServiceSettings => {
            rust_i18n::t!("shell.runtime_alert.open_service_settings").into_owned()
        }
        RecoveryAction::OpenKernelSettings => {
            rust_i18n::t!("shell.runtime_alert.open_kernel_settings").into_owned()
        }
        RecoveryAction::OpenNetworkSettings => {
            rust_i18n::t!("shell.runtime_alert.open_network_settings").into_owned()
        }
        RecoveryAction::OpenProfiles => {
            rust_i18n::t!("shell.runtime_alert.open_profiles").into_owned()
        }
    }
}

/// Localizes well-known canonical error strings stored in [`verve_core::RuntimeSlice::last_error`],
/// returning unrecognized diagnostic strings verbatim.
#[must_use]
pub fn localize_runtime_error_message(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(reason) = TunUnavailableReason::parse_message(trimmed) {
        return localize_tun_unavailable(reason);
    }
    if trimmed == CoreError::NoActiveProfile.to_string() {
        return localize_core_error(&CoreError::NoActiveProfile);
    }
    if trimmed == CoreError::KernelBinaryNotFound.to_string() {
        return localize_core_error(&CoreError::KernelBinaryNotFound);
    }
    if trimmed == CoreError::Kernel(KernelError::ServiceUnavailable).to_string() {
        return localize_kernel_error(&KernelError::ServiceUnavailable);
    }
    if trimmed == CoreError::Kernel(KernelError::NotRunning).to_string() {
        return localize_kernel_error(&KernelError::NotRunning);
    }
    if trimmed == CoreError::Kernel(KernelError::Timeout).to_string() {
        return localize_kernel_error(&KernelError::Timeout);
    }
    trimmed.to_owned()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use verve_core::compiler::CompileDiagnostic;
    use verve_core::config::SchemaDomain;
    use verve_core::kernel::ConfigDiagnostic;

    use super::*;
    use crate::i18n::apply_locale;

    #[test]
    fn localizes_actionable_errors_and_preserves_technical_details() {
        let _locale_guard = crate::i18n::LOCALE_TEST_LOCK
            .write()
            .expect("acquire locale write lock");
        apply_locale("zh-CN");

        assert!(localize_core_error(&CoreError::NoActiveProfile).contains("活动配置"));
        assert!(localize_core_error(&CoreError::KernelBinaryNotFound).contains("Mihomo"));
        assert!(localize_core_error(&CoreError::ProfileNotFound("work".into())).contains("work"));
        assert!(
            localize_core_error(&CoreError::TunUnavailable(
                TunUnavailableReason::InsufficientPrivileges
            ))
            .contains("特权服务")
        );
        assert!(
            localize_core_error(&CoreError::TunUnavailable(
                TunUnavailableReason::DeviceCreationFailed
            ))
            .contains("内核日志")
        );
        assert!(localize_core_error(&CoreError::ChannelClosed).contains("通道"));

        assert!(localize_kernel_error(&KernelError::NotRunning).contains("未运行"));
        assert!(localize_kernel_error(&KernelError::AlreadyRunning { pid: 4242 }).contains("4242"));
        assert!(localize_kernel_error(&KernelError::ServiceUnavailable).contains("特权服务"));
        assert!(localize_kernel_error(&KernelError::Timeout).contains("超时"));
        assert!(
            localize_kernel_error(&KernelError::ValidationFailed(vec![ConfigDiagnostic {
                line: Some(3),
                column: None,
                message: "invalid proxy type".into(),
            }]))
            .contains("invalid proxy type")
        );
        assert!(
            localize_kernel_error(&KernelError::ValidationFailed(vec![
                ConfigDiagnostic {
                    line: Some(1),
                    column: None,
                    message: "err 1".into(),
                },
                ConfigDiagnostic {
                    line: Some(2),
                    column: None,
                    message: "err 2".into(),
                },
            ]))
            .contains("2")
        );

        assert!(
            localize_sync_error(&SyncError::InvalidPassphraseOrCorrupt("bad tag".into()))
                .contains("解密口令")
        );
        assert!(localize_sync_error(&SyncError::NotFound("snap-1".into())).contains("snap-1"));
        assert!(localize_sync_error(&SyncError::Backend("HTTP 401".into())).contains("HTTP 401"));
        assert!(localize_sync_error(&SyncError::Backend("HTTP 401".into())).contains("鉴权"));
        assert!(
            localize_sync_error(&SyncError::InsufficientStorage(
                "server storage quota exceeded (HTTP 507)".into()
            ))
            .contains("507")
        );
        assert!(localize_webdav_sync_error("request timed out after 30s").contains("超时"));
        assert!(
            localize_webdav_sync_error("invalid peer certificate: UnknownIssuer").contains("证书")
        );

        let sub_zh = localize_core_error(&CoreError::Subscription("HTTP 502 bad gateway".into()));
        assert!(sub_zh.contains("订阅处理失败"));
        assert!(sub_zh.contains("HTTP 502 bad gateway"));

        let compile_zh = localize_core_error(&CoreError::Compile(CompileDiagnostic {
            stage: "profile-merge".into(),
            line: Some(12),
            column: None,
            message: "expected mapping".into(),
        }));
        assert!(compile_zh.contains("配置编译失败"));
        assert!(compile_zh.contains("expected mapping"));

        let cfg_zh = localize_config_error(&ConfigError::UnsupportedSchemaVersion {
            domain: SchemaDomain::Syncable,
            found: 9,
            max_supported: 3,
        });
        assert!(cfg_zh.contains("v9"));
        assert!(cfg_zh.contains("v3"));

        let persist_zh = localize_config_error(&ConfigError::Persist {
            path: PathBuf::from("settings.toml"),
            source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        });
        assert!(persist_zh.contains("settings.toml"));
        assert!(persist_zh.contains("denied"));

        let sys_zh = localize_sys_error(&SysError::Proxy("registry locked".into()));
        assert!(sys_zh.contains("系统代理"));
        assert!(sys_zh.contains("registry locked"));

        // Runtime last_error translation recognizes canonical messages and preserves raw diagnostics.
        assert!(
            localize_runtime_error_message(
                TunUnavailableReason::InsufficientPrivileges.as_message()
            )
            .contains("特权服务")
        );
        assert!(
            localize_runtime_error_message(&CoreError::KernelBinaryNotFound.to_string())
                .contains("内核路径")
        );
        assert_eq!(
            localize_runtime_error_message("Mihomo exited unexpectedly with code 1"),
            "Mihomo exited unexpectedly with code 1"
        );

        // Switch to en-US and verify English translations as well.
        apply_locale("en-US");
        assert!(localize_core_error(&CoreError::NoActiveProfile).contains("No active profile"));
        assert!(
            localize_core_error(&CoreError::TunUnavailable(
                TunUnavailableReason::InsufficientPrivileges
            ))
            .contains("Verve Privileged Service")
        );
        assert!(
            localize_sync_error(&SyncError::InvalidPassphraseOrCorrupt("bad tag".into()))
                .contains("Invalid backup passphrase")
        );
        let sub_en = localize_core_error(&CoreError::Subscription("HTTP 502".into()));
        assert!(sub_en.contains("Subscription error"));
        assert!(sub_en.contains("HTTP 502"));
        assert!(
            localize_runtime_error_message(TunUnavailableReason::DeviceCreationFailed.as_message())
                .contains("conflicting TUN adapter")
        );

        // Structured RuntimeFault and typed PortInUse / ServiceIpc localization.
        apply_locale("zh-CN");
        let port_err = CoreError::PortInUse {
            port: 7897,
            detail: "(127.0.0.1:7897): address in use".into(),
        };
        let port_zh = localize_core_error(&port_err);
        assert!(port_zh.contains("7897") && port_zh.contains("占用"));
        let port_fault = RuntimeFault::from_core_error(&port_err);
        assert_eq!(
            port_fault.primary_action,
            Some(RecoveryAction::OpenNetworkSettings)
        );
        assert!(localize_runtime_fault(&port_fault).contains("7897"));
        assert_eq!(
            localize_recovery_action(RecoveryAction::OpenNetworkSettings),
            "网络设置"
        );

        let ipc_err = CoreError::Kernel(KernelError::ServiceIpc {
            kind: ServiceErrorKind::UntrustedBinary,
            message: "binary outside trusted dir".into(),
        });
        assert!(localize_core_error(&ipc_err).contains("白名单"));
        let ipc_fault = RuntimeFault::from_core_error(&ipc_err);
        assert_eq!(
            ipc_fault.primary_action,
            Some(RecoveryAction::RepairService)
        );

        apply_locale("en-US");
        assert!(localize_core_error(&port_err).contains("7897"));
        assert_eq!(
            localize_recovery_action(RecoveryAction::OpenProfiles),
            "Open Profiles"
        );
        assert_eq!(
            localize_recovery_action(RecoveryAction::SwitchToDirectMode),
            "Switch to Direct Mode"
        );
        assert!(
            localize_tun_unavailable(TunUnavailableReason::ServiceNotInstalled)
                .contains("Verve Privileged Service")
        );
        assert!(
            localize_tun_unavailable(TunUnavailableReason::ServiceNeedsRepair).contains("repair")
        );
        for reason in [
            ServiceDriftReason::VersionMismatch,
            ServiceDriftReason::BinaryOutsideTrustedDirs,
            ServiceDriftReason::UnpinnedUserWritableBinary,
            ServiceDriftReason::KernelDigestChanged,
            ServiceDriftReason::OwnerSidMismatch,
        ] {
            let fault = RuntimeFault::service_needs_repair_with_drift(
                ServiceErrorKind::UntrustedBinary,
                Some(reason),
                None,
            );
            let msg = localize_runtime_fault(&fault);
            assert!(
                !msg.is_empty() && !msg.contains("%{"),
                "missing en-US copy for {reason:?}: {msg}"
            );
        }

        apply_locale("zh-CN");
        assert_eq!(
            localize_recovery_action(RecoveryAction::SwitchToDirectMode),
            "切换为直连模式"
        );
        for reason in [
            ServiceDriftReason::VersionMismatch,
            ServiceDriftReason::BinaryOutsideTrustedDirs,
            ServiceDriftReason::UnpinnedUserWritableBinary,
            ServiceDriftReason::KernelDigestChanged,
            ServiceDriftReason::OwnerSidMismatch,
        ] {
            let msg = localize_service_drift_reason(reason);
            assert!(
                !msg.is_empty() && !msg.contains("%{"),
                "missing zh-CN copy for {reason:?}: {msg}"
            );
        }
    }
}
