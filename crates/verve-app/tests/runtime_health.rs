//! Title-bar health indicator states for automatic crash recovery and the first-start geo
//! database download.

use verve_app::i18n::apply_locale;
use verve_app::shell::window::{
    resolve_health_indicator, resolve_health_indicator_for_mode, resolve_runtime_alert_message,
    resolve_runtime_alert_message_for_mode, service_unavailable_in_service_mode,
};
use verve_core::{
    CoreError, GeoDataState, KernelRecoveryState, KernelTransitionState, RuntimeFault,
    RuntimeSlice, ServiceErrorKind, ServiceStatus, TunUnavailableReason,
};
use verve_ui_kit::KernelHealthState;

#[test]
fn health_indicator_reflects_recovery_and_geo_download() {
    apply_locale("en-US");

    let restarting = RuntimeSlice {
        kernel_recovery: KernelRecoveryState::Restarting {
            attempt: 2,
            max_attempts: 3,
            retry_at_unix_secs: 0,
            reason: "proxy kernel exited unexpectedly".into(),
        },
        last_error: Some("proxy kernel exited unexpectedly".into()),
        ..RuntimeSlice::default()
    };
    let (state, label) = resolve_health_indicator(&restarting);
    assert_eq!(state, KernelHealthState::Starting);
    assert_eq!(label, "Restarting (2/3)");

    let gave_up = RuntimeSlice {
        kernel_recovery: KernelRecoveryState::GaveUp {
            crashes: 4,
            reason: "crash".into(),
        },
        last_error: Some("crash (automatic restart stopped)".into()),
        ..RuntimeSlice::default()
    };
    assert_eq!(
        resolve_health_indicator(&gave_up).0,
        KernelHealthState::Fault
    );

    let downloading = RuntimeSlice {
        geo_data: GeoDataState::Downloading {
            file: "GeoSite.dat".into(),
            index: 0,
            count: 2,
            received_bytes: 50,
            total_bytes: Some(100),
        },
        ..RuntimeSlice::default()
    };
    let (state, label) = resolve_health_indicator(&downloading);
    assert_eq!(state, KernelHealthState::Starting);
    assert_eq!(label, "Downloading geo data 25%");

    let geo_failed = RuntimeSlice {
        geo_data: GeoDataState::Failed {
            message: "GeoSite.dat: HTTP 404".into(),
        },
        ..RuntimeSlice::default()
    };
    let (state, label) = resolve_health_indicator(&geo_failed);
    assert_eq!(state, KernelHealthState::Fault);
    assert_eq!(label, "Geo data download failed");

    let running = RuntimeSlice {
        kernel_running: true,
        mixed_port: 7897,
        ..RuntimeSlice::default()
    };
    let (state, label) = resolve_health_indicator(&running);
    assert_eq!(state, KernelHealthState::Running);
    assert_eq!(label, "Running");
    assert!(!label.contains("7897"));

    apply_locale("zh-CN");
    let (zh_state, zh_label) = resolve_health_indicator(&running);
    assert_eq!(zh_state, KernelHealthState::Running);
    assert_eq!(zh_label, "内核运行中");
    assert!(!zh_label.contains("7897"));

    apply_locale("en-US");
    assert_eq!(
        resolve_health_indicator(&RuntimeSlice::default()).0,
        KernelHealthState::Stopped
    );

    // Canonical TUN runtime errors localize dynamically across locales while raw diagnostics pass through.
    let tun_fault = RuntimeSlice {
        last_error: Some(TunUnavailableReason::InsufficientPrivileges.to_string()),
        ..RuntimeSlice::default()
    };
    apply_locale("zh-CN");
    assert!(
        resolve_runtime_alert_message(&tun_fault)
            .unwrap()
            .contains("Verve 特权服务")
    );
    apply_locale("en-US");
    assert!(
        resolve_runtime_alert_message(&tun_fault)
            .unwrap()
            .contains("Verve Privileged Service")
    );

    let raw_fault = RuntimeSlice {
        last_error: Some("Mihomo exited unexpectedly with code 1".into()),
        ..RuntimeSlice::default()
    };
    apply_locale("zh-CN");
    assert_eq!(
        resolve_runtime_alert_message(&raw_fault).as_deref(),
        Some("Mihomo exited unexpectedly with code 1")
    );

    // Pipe access denial (`os error 5`) classified as `Unauthorized` surfaces localized repair guidance.
    let service_auth_fault = RuntimeSlice {
        service_needs_repair: true,
        service_error_kind: Some(verve_core::ServiceErrorKind::Unauthorized),
        last_error: Some("kernel error: kernel I/O error: Access is denied. (os error 5)".into()),
        ..RuntimeSlice::default()
    };
    apply_locale("zh-CN");
    assert_eq!(
        resolve_health_indicator(&service_auth_fault).0,
        KernelHealthState::Fault
    );
    let zh_auth_msg = resolve_runtime_alert_message(&service_auth_fault).unwrap();
    assert!(zh_auth_msg.contains("特权服务") && !zh_auth_msg.contains("os error 5"));
    apply_locale("en-US");
    let en_auth_msg = resolve_runtime_alert_message(&service_auth_fault).unwrap();
    assert!(en_auth_msg.contains("Privileged service") && !en_auth_msg.contains("os error 5"));

    // Unreachable service (`os error 2`) in Service Mode surfaces actionable service-recovery
    // messaging instead of raw OS I/O text, while Direct Mode does not flag service recovery.
    let service_unreachable = RuntimeSlice {
        service_status: ServiceStatus::Unavailable {
            reason: Some("kernel I/O error: os error 2".into()),
        },
        service_error_kind: Some(ServiceErrorKind::Unreachable),
        last_error: Some("kernel error: kernel I/O error: os error 2".into()),
        ..RuntimeSlice::default()
    };
    assert!(service_unavailable_in_service_mode(
        &service_unreachable,
        true
    ));
    assert!(!service_unavailable_in_service_mode(
        &service_unreachable,
        false
    ));
    apply_locale("zh-CN");
    let zh_unreach = resolve_runtime_alert_message_for_mode(&service_unreachable, true).unwrap();
    assert!(zh_unreach.contains("特权服务") && !zh_unreach.contains("os error 2"));
    apply_locale("en-US");
    let en_unreach = resolve_runtime_alert_message_for_mode(&service_unreachable, true).unwrap();
    assert!(en_unreach.contains("privileged service") && !en_unreach.contains("os error 2"));

    // Backend kernel_transition state surfaces Starting in the health indicator.
    let transitioning = RuntimeSlice {
        kernel_transition: KernelTransitionState::Restarting,
        ..RuntimeSlice::default()
    };
    assert_eq!(
        resolve_health_indicator_for_mode(&transitioning, false).0,
        KernelHealthState::Starting
    );

    // Structured kernel_fault aligns shell health indicator and runtime alert message.
    let port_conflict = RuntimeSlice {
        kernel_fault: Some(RuntimeFault::from_core_error(&CoreError::PortInUse {
            port: 7897,
            detail: "address already in use".into(),
        })),
        ..RuntimeSlice::default()
    };
    assert_eq!(
        resolve_health_indicator_for_mode(&port_conflict, false).0,
        KernelHealthState::Fault
    );
    apply_locale("zh-CN");
    assert!(
        resolve_runtime_alert_message_for_mode(&port_conflict, false)
            .unwrap()
            .contains("7897")
    );
    apply_locale("en-US");
    assert!(
        resolve_runtime_alert_message_for_mode(&port_conflict, false)
            .unwrap()
            .contains("7897")
    );
}
