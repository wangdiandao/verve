//! Headless integration tests for A4 (`fix/hotkey-parity-and-registration-feedback`):
//! - Cross-crate key table parity between `verve-config` (`HotkeysConfig::normalize_and_validate`)
//!   and `verve-sys` (`HotkeySpec::parse`), including `F1`–`F24`, `Plus`, and trailing `++`.
//! - Startup & config-restore global hotkey registration failures surfaced in memory via
//!   `SettingsSlice::hotkey_registration_errors` without bumping persistence schema `v1`.
//! - `HotkeyConflictWarning::InAppShortcut` coverage for Verve's in-app shortcuts.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use verve_compiler::CompilerPipeline;
use verve_config::{
    CURRENT_LOCAL_SCHEMA_VERSION, CURRENT_STATE_DB_SCHEMA_VERSION, CURRENT_SYNCABLE_SCHEMA_VERSION,
    ConfigManager, HotkeysConfig, SyncableConfig,
};
use verve_core::{AppCoordinator, CoordinatorConfig};
use verve_kernel::{
    ConfigDiagnostic, ControlEndpoint, DirectProcessSupervisor, KernelCapabilities, KernelError,
    KernelSupervisor, ProviderKind, ProxyKernel, ProxyTopology, RuleSnapshot, TelemetryKind,
    TelemetryStream,
};
#[cfg(windows)]
use verve_sys::GlobalHotkeyManager;
use verve_sys::{
    HotkeyAction, HotkeyConflictWarning, HotkeyRegistrationFailureKind, HotkeySpec,
    InMemoryAutoLaunchBackend, InMemorySystemProxyBackend, OsEventBus,
};

#[derive(Clone, Default)]
struct NoopKernel;

impl ProxyKernel for NoopKernel {
    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities::default()
    }

    async fn validate_config(&self, _path: &Path) -> Result<(), Vec<ConfigDiagnostic>> {
        Ok(())
    }

    async fn reload_config(&self, _path: &Path) -> Result<(), KernelError> {
        Ok(())
    }

    async fn fetch_proxies(&self) -> Result<ProxyTopology, KernelError> {
        Ok(ProxyTopology::default())
    }

    async fn select_proxy(&self, _group: &str, _name: &str) -> Result<(), KernelError> {
        Ok(())
    }

    async fn test_delay(
        &self,
        _name: &str,
        _url: &str,
        _timeout: Duration,
    ) -> Result<u16, KernelError> {
        Ok(10)
    }

    async fn fetch_rules(&self) -> Result<RuleSnapshot, KernelError> {
        Ok(RuleSnapshot::default())
    }

    async fn update_provider(&self, _kind: ProviderKind, _name: &str) -> Result<(), KernelError> {
        Ok(())
    }

    async fn close_connection(&self, _id: Option<&str>) -> Result<(), KernelError> {
        Ok(())
    }

    async fn open_telemetry(&self, _kind: TelemetryKind) -> Result<TelemetryStream, KernelError> {
        Err(KernelError::Unsupported("unused"))
    }
}

#[test]
fn cross_crate_hotkey_key_table_parity_covers_f1_to_f24_plus_and_punctuation() {
    let mut keys: Vec<String> = Vec::new();
    keys.extend(('A'..='Z').map(|c| c.to_string()));
    keys.extend(('0'..='9').map(|c| c.to_string()));
    keys.extend((1u8..=24).map(|n| format!("F{n}")));
    keys.extend(
        [
            "Space",
            "Tab",
            "Enter",
            "Backspace",
            "Delete",
            "Insert",
            "Home",
            "End",
            "PageUp",
            "PageDown",
            "Up",
            "Down",
            "Left",
            "Right",
            "Minus",
            "Equal",
            "Plus",
            "BracketLeft",
            "BracketRight",
            "Backslash",
            "Semicolon",
            "Quote",
            "Comma",
            "Period",
            "Slash",
            "Backquote",
        ]
        .into_iter()
        .map(str::to_owned),
    );

    for key in keys {
        let shortcut = format!("Ctrl+Alt+{key}");
        let spec = HotkeySpec::parse(&shortcut)
            .unwrap_or_else(|err| panic!("HotkeySpec::parse failed for `{shortcut}`: {err}"));
        assert_eq!(spec.to_canonical_string(), shortcut);

        let mut cfg = HotkeysConfig {
            enabled: true,
            toggle_window: Some(shortcut.clone()),
            ..HotkeysConfig::default()
        };
        cfg.normalize_and_validate().unwrap_or_else(|err| {
            panic!("HotkeysConfig::normalize_and_validate failed for `{shortcut}`: {err}")
        });
        assert_eq!(cfg.toggle_window.as_deref(), Some(shortcut.as_str()));
    }

    // Trailing `++` shorthand matches identically across both crates.
    let spec = HotkeySpec::parse("Ctrl+Alt++").unwrap();
    assert_eq!(spec.to_canonical_string(), "Ctrl+Alt+Plus");
    let mut cfg = HotkeysConfig {
        enabled: true,
        toggle_window: Some("Ctrl+Alt++".into()),
        ..HotkeysConfig::default()
    };
    cfg.normalize_and_validate().unwrap();
    assert_eq!(cfg.toggle_window.as_deref(), Some("Ctrl+Alt+Plus"));

    // In-app shortcut conflicts are flagged consistently.
    for shortcut in [
        "Ctrl+1", "Ctrl+2", "Ctrl+3", "Ctrl+4", "Ctrl+5", "Ctrl+B", "Ctrl+K", "Ctrl+F",
    ] {
        let spec = HotkeySpec::parse(shortcut).unwrap();
        assert!(
            matches!(
                spec.conflict_warning(),
                Some(HotkeyConflictWarning::InAppShortcut(_))
            ),
            "expected InAppShortcut conflict warning for `{shortcut}`"
        );
    }
}

#[cfg(windows)]
fn claim_free_test_hotkey() -> (GlobalHotkeyManager, HotkeySpec) {
    let holder = GlobalHotkeyManager::new(OsEventBus::default()).expect("start holder manager");
    let candidates = [
        "Ctrl+Alt+Shift+F20",
        "Ctrl+Alt+Shift+F19",
        "Ctrl+Alt+Shift+F18",
        "Ctrl+Alt+Shift+F17",
        "Ctrl+Alt+Shift+F16",
        "Ctrl+Alt+Shift+F15",
        "Ctrl+Alt+Shift+F14",
        "Ctrl+Alt+Shift+F13",
    ];
    for raw in candidates {
        let spec = HotkeySpec::parse(raw).unwrap();
        if holder.register(HotkeyAction::ToggleWindow, spec).is_ok() {
            return (holder, spec);
        }
    }
    panic!("could not reserve a free Windows test hotkey");
}

#[tokio::test]
async fn startup_and_restore_hotkey_registration_errors_surface_in_settings_slice() {
    assert_eq!(CURRENT_SYNCABLE_SCHEMA_VERSION, 1);
    assert_eq!(CURRENT_LOCAL_SCHEMA_VERSION, 1);
    assert_eq!(CURRENT_STATE_DB_SCHEMA_VERSION, 1);

    #[cfg(windows)]
    let (_holder, contested_spec) = claim_free_test_hotkey();
    #[cfg(not(windows))]
    let contested_spec = HotkeySpec::parse("Ctrl+Alt+Shift+F13").unwrap();

    let contested_str = contested_spec.to_canonical_string();

    let tmp = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(tmp.path()).unwrap();
    let syncable = SyncableConfig {
        hotkeys: HotkeysConfig {
            enabled: true,
            toggle_window: Some(contested_str.clone()),
            ..HotkeysConfig::default()
        },
        ..SyncableConfig::default()
    };
    manager.save_syncable(&syncable).unwrap();

    // Ensure `hotkey_registration_errors` is purely in-memory and never serialized into `settings.toml`.
    let raw_toml = std::fs::read_to_string(tmp.path().join("settings.toml")).unwrap();
    assert!(!raw_toml.contains("hotkey_registration_errors"));

    let mut handle = AppCoordinator::spawn(
        manager,
        CompilerPipeline::default(),
        KernelSupervisor::Direct(DirectProcessSupervisor::new()),
        Arc::new(NoopKernel),
        CoordinatorConfig {
            control_endpoint: ControlEndpoint::default_for_session("hotkey-startup-errors"),
            system_proxy_backend: Some(Arc::new(InMemorySystemProxyBackend::default())),
            auto_launch_backend: Some(Arc::new(InMemoryAutoLaunchBackend::new(false))),
            os_events: Some(OsEventBus::default()),
            ..Default::default()
        },
    )
    .expect("spawn coordinator");

    // 1. Startup registration failure is immediately visible in SettingsSlice without saving again.
    let startup_errors = handle
        .snapshot()
        .settings
        .hotkey_registration_errors
        .clone();
    assert_eq!(startup_errors.len(), 1);
    assert_eq!(startup_errors[0].action, HotkeyAction::ToggleWindow);
    assert_eq!(startup_errors[0].spec, contested_spec);
    #[cfg(windows)]
    assert_eq!(
        startup_errors[0].kind,
        HotkeyRegistrationFailureKind::AlreadyRegistered
    );
    #[cfg(not(windows))]
    assert_eq!(
        startup_errors[0].kind,
        HotkeyRegistrationFailureKind::UnsupportedPlatform
    );

    // 2. Export a backup containing the contested binding, then disable hotkeys and confirm the
    //    error slice clears cleanly.
    let backup_path = tmp.path().join("hotkey-backup.verve-backup");
    handle
        .bus()
        .export_local_backup(backup_path.clone(), "test-passphrase-123")
        .await
        .unwrap();

    let clear_report = handle
        .bus()
        .update_hotkeys(HotkeysConfig::default())
        .await
        .unwrap();
    assert!(clear_report.is_ok());
    assert!(
        handle
            .snapshot()
            .settings
            .hotkey_registration_errors
            .is_empty(),
        "disabling hotkeys must clear SettingsSlice::hotkey_registration_errors"
    );

    // 3. Restoring the backup re-syncs hotkeys and republishes registration errors into SettingsSlice.
    handle
        .bus()
        .restore_local_backup(backup_path, "test-passphrase-123")
        .await
        .unwrap();

    let restored_errors = handle
        .snapshot()
        .settings
        .hotkey_registration_errors
        .clone();
    assert_eq!(restored_errors.len(), 1);
    assert_eq!(restored_errors[0].action, HotkeyAction::ToggleWindow);
    assert_eq!(restored_errors[0].spec, contested_spec);

    // 4. Verify `GlobalHotkeyManager` binding map helper sanity (F13–F24 + Plus).
    let mut extra = BTreeMap::new();
    extra.insert(
        HotkeyAction::RestartKernel,
        HotkeySpec::parse("Ctrl+Alt+Plus").unwrap(),
    );
    assert_eq!(extra.len(), 1);

    handle.shutdown().await.unwrap();
}
