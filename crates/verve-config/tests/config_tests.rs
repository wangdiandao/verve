use std::collections::BTreeMap;
use std::path::PathBuf;

use verve_config::{
    APP_ID, APP_NAME, APP_ORG, APP_QUALIFIER, CURRENT_LOCAL_SCHEMA_VERSION, CURRENT_SCHEMA_VERSION,
    CURRENT_SYNCABLE_SCHEMA_VERSION, ConfigError, ConfigManager, DEFAULT_DELAY_TEST_URL,
    DEFAULT_DNS_RAW_YAML, DEFAULT_EXTERNAL_CONTROLLER_ADDR, DEFAULT_SYSPROXY_GUARD_INTERVAL_SECS,
    DnsConfig, ExternalControllerConfig, GENERATED_CONTROLLER_SECRET_LEN, HotkeysConfig,
    LocalMachineConfig, ProfileEntry, ProfileSource, ProfileUsage, REDACTED_PLACEHOLDER,
    SchemaDomain, StateStore, SyncableConfig, TunConfig, WebDavConfig, atomic_write_str,
    generate_controller_secret, normalize_hotkey_shortcut, normalize_locale, sanitize_yaml_secrets,
};

#[test]
fn canonical_app_id_and_default_data_dir() {
    assert_eq!(APP_QUALIFIER, "io.github.wangdiandao");
    assert_eq!(APP_ORG, "Verve");
    assert_eq!(APP_NAME, "Verve");
    assert_eq!(APP_ID, "io.github.wangdiandao.verve");

    let dir = ConfigManager::default_data_dir().expect("default data dir must resolve");
    let rendered = dir.to_string_lossy();
    assert!(
        rendered.contains("Verve") || rendered.contains("verve"),
        "expected default data dir to contain Verve, got: {rendered}"
    );
}

#[test]
fn generate_controller_secret_is_strong_alphanumeric_and_unique() {
    let s1 = generate_controller_secret();
    let s2 = generate_controller_secret();

    assert_eq!(s1.len(), GENERATED_CONTROLLER_SECRET_LEN);
    assert!(s1.len() >= 16);
    assert!(s1.bytes().all(|b| b.is_ascii_alphanumeric()));
    assert_ne!(s1, s2);

    let mut cfg = ExternalControllerConfig {
        enabled: true,
        secret: s1,
        ..Default::default()
    };
    cfg.normalize_and_validate()
        .expect("CSPRNG secret must pass ExternalControllerConfig validation");
}

#[test]
fn cvr_daily_driver_fields_defaults_validation_and_web_page_urls() {
    let defaults = SyncableConfig::default();
    assert!(defaults.unified_delay);
    assert!(defaults.tcp_concurrent);
    assert!(defaults.auto_close_connections);
    assert_eq!(
        DEFAULT_DELAY_TEST_URL,
        "http://cp.cloudflare.com/generate_204"
    );
    assert_eq!(defaults.default_delay_test_url, DEFAULT_DELAY_TEST_URL);
    assert_eq!(defaults.default_delay_test_timeout_ms, 10_000);
    assert!(defaults.use_default_bypass);
    assert!(defaults.sysproxy_guard_enabled);
    assert_eq!(
        defaults.sysproxy_guard_interval_secs,
        DEFAULT_SYSPROXY_GUARD_INTERVAL_SECS
    );
    assert!(defaults.auto_disable_sysproxy_on_tun);
    assert_eq!(defaults.tun.stack, "mips");
    assert!(!defaults.tun.strict_route);
    assert!(defaults.profile_web_page_urls.is_empty());

    // Legacy TOML omitting the new CVR fields deserializes cleanly with safe defaults.
    let legacy = SyncableConfig::from_toml_str("schema_version = 1\nproxy_mode = \"rule\"\n")
        .expect("legacy TOML must load");
    assert!(legacy.unified_delay);
    assert!(legacy.tcp_concurrent);
    assert!(legacy.auto_close_connections);
    assert!(legacy.use_default_bypass);
    assert!(legacy.sysproxy_guard_enabled);
    assert_eq!(legacy.sysproxy_guard_interval_secs, 30);
    assert!(legacy.auto_disable_sysproxy_on_tun);
    assert_eq!(legacy.tun.stack, "mips");
    assert!(!legacy.tun.strict_route);
    assert!(legacy.profile_web_page_urls.is_empty());

    // Explicit `unified_delay = false` / `tcp_concurrent = false` / `auto_close_connections = false`
    // in an existing config is preserved.
    let explicit_off = SyncableConfig::from_toml_str(
        "schema_version = 1\nproxy_mode = \"rule\"\nunified_delay = false\ntcp_concurrent = false\nauto_close_connections = false\n",
    )
    .expect("explicit booleans=false must load");
    assert!(!explicit_off.unified_delay);
    assert!(!explicit_off.tcp_concurrent);
    assert!(!explicit_off.auto_close_connections);

    // Out-of-range sysproxy_guard_interval_secs is rejected.
    for bad_interval in [0u64, 4, 3601] {
        let bad = SyncableConfig {
            sysproxy_guard_interval_secs: bad_interval,
            ..Default::default()
        };
        assert!(matches!(
            bad.to_toml_string(),
            Err(ConfigError::InvalidField {
                field: "sysproxy_guard_interval_secs",
                ..
            })
        ));
    }

    // profile_web_page_url helpers + sanitization.
    let mut cfg = SyncableConfig::default();
    cfg.set_profile_web_page_url(
        "p1",
        Some("  https://portal.example.com/user?token=SECRET_PORTAL  ".into()),
    );
    assert_eq!(
        cfg.profile_web_page_url("p1"),
        Some("https://portal.example.com/user?token=SECRET_PORTAL")
    );
    let sanitized = cfg.sanitized();
    let scrubbed = sanitized
        .profile_web_page_url("p1")
        .expect("sanitized URL present");
    assert!(!scrubbed.contains("SECRET_PORTAL"));

    // Invalid scheme rejected.
    cfg.set_profile_web_page_url("p2", Some("javascript:alert(1)".into()));
    assert!(matches!(
        cfg.normalize_and_validate(),
        Err(ConfigError::InvalidField {
            field: "profile_web_page_urls",
            ..
        })
    ));

    // Clearing removes the entry.
    cfg.set_profile_web_page_url("p2", None);
    cfg.normalize_and_validate().unwrap();
    assert_eq!(cfg.profile_web_page_url("p2"), None);
}

#[test]
fn syncable_and_local_configs_round_trip() {
    let syncable = SyncableConfig {
        schema_version: CURRENT_SCHEMA_VERSION,
        proxy_mode: "Global".into(),
        mixed_port: 17890,
        allow_lan: true,
        ipv6: true,
        log_level: "warn".into(),
        system_proxy_enabled: true,
        system_proxy_bypass: vec!["localhost".into(), "127.0.0.1/8".into()],
        use_default_bypass: false,
        sysproxy_guard_enabled: true,
        sysproxy_guard_interval_secs: 45,
        auto_disable_sysproxy_on_tun: true,
        tun_enabled: true,
        tun: TunConfig {
            stack: "GVisor".into(),
            auto_route: true,
            strict_route: false,
            dns_hijack: vec![" any:53 ".into(), "".into()],
            mtu: 1500,
            route_exclude_address: vec![" 192.168.0.0/16 ".into(), "   ".into()],
            exclude_interface: vec![" Tailscale ".into(), "".into()],
            include_interface: Vec::new(),
            auto_detect_interface: Some(false),
        },
        active_profile_id: Some("prof-remote".into()),
        profiles: vec![
            ProfileEntry {
                id: "prof-local".into(),
                name: "Local Profile".into(),
                source: ProfileSource::Local,
                file_name: "local.yaml".into(),
                merge_file_name: Some("local.merge.yaml".into()),
                script_file_name: None,
            },
            ProfileEntry {
                id: "prof-remote".into(),
                name: "Work Sub".into(),
                source: ProfileSource::Remote {
                    url: "https://example.com/sub.yaml".into(),
                    update_interval_mins: Some(120),
                    use_proxy: true,
                    user_agent: Some("CustomAgent/1.0".into()),
                    timeout_secs: Some(30),
                    accept_invalid_certs: true,
                },
                file_name: "work.yaml".into(),
                merge_file_name: None,
                script_file_name: Some("work.js".into()),
            },
        ],
        profile_node_sources: BTreeMap::new(),
        rule_library: Default::default(),
        profile_web_page_urls: BTreeMap::from([(
            "prof-remote".into(),
            "https://example.com/dashboard".into(),
        )]),
        global_merge_enabled: true,
        global_script_enabled: false,
        quick_rules: vec!["DOMAIN-SUFFIX,example.com,Proxy".into()],
        theme_mode: "Dark".into(),
        theme_seed_color: Some(0xFF1A_6585),
        locale: "en-US".into(),
        default_delay_test_url: "  https://cp.cloudflare.com/generate_204  ".into(),
        default_delay_test_timeout_ms: 4_500,
        unified_delay: true,
        tcp_concurrent: true,
        sniffer_mode: Some(verve_config::SnifferMode::On),
        find_process_mode: "always".into(),
        geo_auto_update_interval_days: 14,
        auto_close_connections: true,
        dns: DnsConfig {
            enabled: true,
            mode: "FORM".into(),
            enhanced_mode: "Fake-IP".into(),
            fake_ip_range: " 198.18.0.1/16 ".into(),
            fake_ip_filter: vec![" *.lan ".into(), "".into()],
            default_nameserver: vec![" 223.5.5.5 ".into()],
            nameserver: vec![" https://doh.pub/dns-query ".into()],
            direct_nameserver: vec![" 119.29.29.29 ".into()],
            fallback: vec![" https://1.1.1.1/dns-query ".into()],
            hosts: BTreeMap::from([(" my.local ".into(), " 127.0.0.1 ".into())]),
            raw_yaml: DEFAULT_DNS_RAW_YAML.into(),
            sniffer_enabled: true,
            respect_rules: false,
            fallback_filter_geoip: Some(false),
        },
        log_retention_days: 14,
        hotkeys: HotkeysConfig {
            enabled: true,
            toggle_window: Some("alt + ctrl + v".into()),
            toggle_system_proxy: Some("Ctrl+Shift+p".into()),
            toggle_tun: Some("win+alt+t".into()),
            cycle_proxy_mode: Some("Ctrl+Alt+F5".into()),
            restart_kernel: Some("   ".into()),
        },
        external_controller: ExternalControllerConfig {
            enabled: true,
            listen_addr: " 127.0.0.1:19090 ".into(),
            secret: "verve-strong-secret-2026".into(),
            cors_allow_origins: vec![" https://yacd.haishan.me ".into(), "".into()],
            cors_allow_private_network: true,
        },
        confirm_on_exit: true,
    };

    let encoded = syncable
        .to_toml_string()
        .expect("syncable TOML serialization must succeed");
    let decoded = SyncableConfig::from_toml_str(&encoded)
        .expect("syncable TOML deserialization must succeed");

    assert_eq!(decoded.proxy_mode, "global");
    assert_eq!(decoded.log_level, "warning");
    assert_eq!(decoded.theme_mode, "dark");
    assert_eq!(decoded.theme_seed_color, Some(0xFF1A_6585));
    assert!(!decoded.use_default_bypass);
    assert!(decoded.sysproxy_guard_enabled);
    assert_eq!(decoded.sysproxy_guard_interval_secs, 45);
    assert!(decoded.auto_disable_sysproxy_on_tun);
    assert_eq!(
        decoded.profile_web_page_url("prof-remote"),
        Some("https://example.com/dashboard")
    );
    assert_eq!(
        decoded.default_delay_test_url,
        "https://cp.cloudflare.com/generate_204"
    );
    assert_eq!(decoded.tun.stack, "gvisor");
    assert_eq!(decoded.tun.dns_hijack, vec!["any:53"]);
    assert_eq!(decoded.tun.route_exclude_address, vec!["192.168.0.0/16"]);
    assert_eq!(decoded.mixed_port, 17890);
    assert_eq!(decoded.profiles, syncable.profiles);
    assert_eq!(decoded.quick_rules, syncable.quick_rules);
    assert!(decoded.hotkeys.enabled);
    assert_eq!(decoded.hotkeys.toggle_window.as_deref(), Some("Ctrl+Alt+V"));
    assert_eq!(
        decoded.hotkeys.toggle_system_proxy.as_deref(),
        Some("Ctrl+Shift+P")
    );
    assert_eq!(decoded.hotkeys.toggle_tun.as_deref(), Some("Win+Alt+T"));
    assert_eq!(
        decoded.hotkeys.cycle_proxy_mode.as_deref(),
        Some("Ctrl+Alt+F5")
    );
    assert_eq!(decoded.hotkeys.restart_kernel, None);
    assert!(decoded.external_controller.enabled);
    assert_eq!(decoded.external_controller.listen_addr, "127.0.0.1:19090");
    assert_eq!(
        decoded.external_controller.secret,
        "verve-strong-secret-2026"
    );
    assert_eq!(
        decoded.external_controller.cors_allow_origins,
        vec!["https://yacd.haishan.me"]
    );
    assert!(decoded.external_controller.cors_allow_private_network);
    assert!(decoded.confirm_on_exit);

    let local = LocalMachineConfig {
        schema_version: CURRENT_SCHEMA_VERSION,
        mihomo_binary_path: Some(PathBuf::from("/usr/local/bin/mihomo")),
        system_proxy_pac_url: Some(
            verve_config::PacUrl::try_from("https://proxy.example/pac".to_owned()).unwrap(),
        ),
        service_mode_enabled: true,
        tun_interface_name: Some("verve-tun0".into()),
        auto_launch: true,
        silent_start: true,
        auto_check_updates: false,
        skipped_update_version: Some("0.1.0".into()),
        webdav: WebDavConfig {
            enabled: true,
            url: "https://dav.example.com/dav".into(),
            username: "alice".into(),
            password: "secret".into(),
            remote_dir: "/verve-backups".into(),
            backup_passphrase: "vault".into(),
            auto_sync_interval_mins: Some(60),
            use_proxy: true,
        },
        window_width: Some(1280),
        window_height: Some(800),
        ui_density: "compact".into(),
        high_contrast: true,
        terminal_shell: Some("zsh".into()),
    };

    let local_encoded = local
        .to_toml_string()
        .expect("local TOML serialization must succeed");
    let local_decoded = LocalMachineConfig::from_toml_str(&local_encoded)
        .expect("local TOML deserialization must succeed");
    assert_eq!(local_decoded, local);
}

#[test]
fn schema_migration_v0_to_v1_and_future_version_rejection() {
    let v0_missing = r#"
        proxy_mode = "DIRECT"
        mixed_port = 8899
    "#;
    let migrated = SyncableConfig::from_toml_str(v0_missing).expect("v0 config must migrate to v1");
    assert_eq!(migrated.schema_version, CURRENT_SCHEMA_VERSION);
    assert_eq!(migrated.proxy_mode, "direct");
    assert_eq!(migrated.mixed_port, 8899);
    assert_eq!(migrated.log_level, "info");
    assert_eq!(migrated.theme_mode, "system");
    assert_eq!(migrated.locale, "zh-CN");

    let v0_local = r#"
        schema_version = 0
        service_mode_enabled = true
        tun_interface_name = "  utun9  "
    "#;
    let migrated_local =
        LocalMachineConfig::from_toml_str(v0_local).expect("v0 local config must migrate");
    assert_eq!(migrated_local.schema_version, CURRENT_SCHEMA_VERSION);
    assert!(migrated_local.service_mode_enabled);
    assert_eq!(migrated_local.tun_interface_name.as_deref(), Some("utun9"));

    let future_sync = format!("schema_version = {}\n", CURRENT_SYNCABLE_SCHEMA_VERSION + 1);
    let err =
        SyncableConfig::from_toml_str(&future_sync).expect_err("future syncable schema must fail");
    assert!(matches!(
        err,
        ConfigError::UnsupportedSchemaVersion {
            domain: SchemaDomain::Syncable,
            found,
            max_supported: CURRENT_SYNCABLE_SCHEMA_VERSION
        } if found == CURRENT_SYNCABLE_SCHEMA_VERSION + 1
    ));

    let future_local = format!("schema_version = {}\n", CURRENT_LOCAL_SCHEMA_VERSION + 5);
    let err_local = LocalMachineConfig::from_toml_str(&future_local)
        .expect_err("future local schema must fail");
    assert!(matches!(
        err_local,
        ConfigError::UnsupportedSchemaVersion {
            domain: SchemaDomain::Local,
            found,
            max_supported: CURRENT_LOCAL_SCHEMA_VERSION
        } if found == CURRENT_LOCAL_SCHEMA_VERSION + 5
    ));
}

#[test]
fn validation_rejects_invalid_enum_fields_and_unsafe_paths() {
    let bad_mode = "proxy_mode = \"invalid\"\n";
    assert!(matches!(
        SyncableConfig::from_toml_str(bad_mode),
        Err(ConfigError::InvalidField {
            field: "proxy_mode",
            ..
        })
    ));

    let mut cfg = SyncableConfig::default();
    cfg.profiles.push(ProfileEntry {
        id: "p1".into(),
        name: "Bad Path".into(),
        source: ProfileSource::Local,
        file_name: "../escape.yaml".into(),
        merge_file_name: None,
        script_file_name: None,
    });
    assert!(matches!(
        cfg.to_toml_string(),
        Err(ConfigError::InvalidField {
            field: "profiles.file_name",
            ..
        })
    ));
}

#[test]
fn locale_normalization_and_validation() {
    for raw in ["zh", "zh-cn", "zh_cn", " ZH-CN ", "Zh_Cn"] {
        assert_eq!(normalize_locale(raw).unwrap(), "zh-CN");
    }
    for raw in ["en", "en-us", "en_us", " EN-US ", "En_Us"] {
        assert_eq!(normalize_locale(raw).unwrap(), "en-US");
    }

    for invalid in ["", "   ", "fr-FR", "zh-TW", "de"] {
        assert!(matches!(
            normalize_locale(invalid),
            Err(ConfigError::InvalidField {
                field: "locale",
                ..
            })
        ));
    }

    let cfg = SyncableConfig::from_toml_str("locale = \"en_us\"\n").unwrap();
    assert_eq!(cfg.locale, "en-US");

    assert!(matches!(
        SyncableConfig::from_toml_str("locale = \"ja-JP\"\n"),
        Err(ConfigError::InvalidField {
            field: "locale",
            ..
        })
    ));
}

#[test]
fn ui_density_normalization_and_validation() {
    for (raw, expected) in [
        ("compact", "compact"),
        (" COMPACT ", "compact"),
        ("standard", "standard"),
        ("Standard", "standard"),
        ("comfortable", "comfortable"),
        (" Comfortable ", "comfortable"),
    ] {
        assert_eq!(verve_config::normalize_ui_density(raw).unwrap(), expected);
    }

    for invalid in ["", "   ", "dense", "tiny", "125%"] {
        assert!(matches!(
            verve_config::normalize_ui_density(invalid),
            Err(ConfigError::InvalidField {
                field: "ui_density",
                ..
            })
        ));
    }

    // Missing `ui_density` in existing `local.toml` falls back to `"standard"`.
    let default_cfg = LocalMachineConfig::from_toml_str("schema_version = 1\n").unwrap();
    assert_eq!(default_cfg.ui_density, verve_config::DEFAULT_UI_DENSITY);

    let parsed = LocalMachineConfig::from_toml_str("ui_density = \" COMPACT \"\n").unwrap();
    assert_eq!(parsed.ui_density, "compact");

    assert!(matches!(
        LocalMachineConfig::from_toml_str("ui_density = \"huge\"\n"),
        Err(ConfigError::InvalidField {
            field: "ui_density",
            ..
        })
    ));
}

#[test]
fn terminal_shell_normalizes_validates_and_round_trips_in_v1_local_toml() {
    assert_eq!(verve_config::CURRENT_LOCAL_SCHEMA_VERSION, 1);

    for (raw, expected) in [
        ("powershell", "powershell"),
        (" PowerShell ", "powershell"),
        ("pwsh", "powershell"),
        ("BASH", "bash"),
        ("zsh", "zsh"),
        (" Fish ", "fish"),
        ("Nushell", "nushell"),
        ("CMD", "cmd"),
    ] {
        assert_eq!(
            verve_config::normalize_terminal_shell(raw).unwrap(),
            expected
        );
    }

    for invalid in ["", "   ", "tcsh", "sh", "ksh"] {
        assert!(matches!(
            verve_config::normalize_terminal_shell(invalid),
            Err(ConfigError::InvalidField {
                field: "terminal_shell",
                ..
            })
        ));
    }

    // Legacy v1 local.toml without `terminal_shell` defaults to `None`.
    let default_cfg = LocalMachineConfig::from_toml_str("schema_version = 1\n").unwrap();
    assert_eq!(default_cfg.terminal_shell, None);
    assert_eq!(default_cfg.schema_version, 1);

    // Whitespace-only value normalizes to `None`.
    let blank_cfg = LocalMachineConfig::from_toml_str("terminal_shell = \"   \"\n").unwrap();
    assert_eq!(blank_cfg.terminal_shell, None);

    // Valid shell canonicalizes and round-trips at schema_version = 1.
    let parsed = LocalMachineConfig::from_toml_str("terminal_shell = \" FISH \"\n").unwrap();
    assert_eq!(parsed.terminal_shell.as_deref(), Some("fish"));
    let toml_out = parsed.to_toml_string().unwrap();
    let reparsed = LocalMachineConfig::from_toml_str(&toml_out).unwrap();
    assert_eq!(reparsed.terminal_shell.as_deref(), Some("fish"));
    assert_eq!(reparsed.schema_version, 1);

    // Invalid shell returns InvalidField.
    assert!(matches!(
        LocalMachineConfig::from_toml_str("terminal_shell = \"tcsh\"\n"),
        Err(ConfigError::InvalidField {
            field: "terminal_shell",
            ..
        })
    ));
}

#[test]
fn atomic_write_replaces_existing_file_without_leftover_temps() {
    let dir = tempfile::tempdir().expect("tempdir creation must succeed");
    let target = dir.path().join("nested").join("settings.toml");

    atomic_write_str(&target, "first = 1\n").expect("initial atomic write must succeed");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "first = 1\n");

    atomic_write_str(&target, "second = 2\n").expect("replacement atomic write must succeed");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "second = 2\n");

    let entries: Vec<_> = std::fs::read_dir(target.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0], "settings.toml");
}

#[test]
fn state_store_enables_wal_and_persists_across_reopen() {
    let dir = tempfile::tempdir().expect("tempdir creation must succeed");
    let db_path = dir.path().join("state.db");

    {
        let store = StateStore::open(&db_path).expect("state store open must succeed");
        assert_eq!(store.journal_mode().unwrap(), "wal");

        store
            .upsert_profile_usage(&ProfileUsage {
                profile_id: "p1".into(),
                upload_bytes: 1_024,
                download_bytes: 2_048,
                total_bytes: Some(10_485_760),
                expire_unix_secs: Some(1_800_000_000),
                updated_at_unix_secs: 1_700_000_000,
            })
            .unwrap();
        store
            .upsert_profile_usage(&ProfileUsage {
                profile_id: "p2".into(),
                upload_bytes: 512,
                download_bytes: 256,
                total_bytes: None,
                expire_unix_secs: None,
                updated_at_unix_secs: 1_700_000_010,
            })
            .unwrap();

        store
            .set_proxy_selection("p1", "Proxy", "tokyo-01")
            .unwrap();
        store
            .set_proxy_selection("p1", "Proxy", "osaka-02")
            .unwrap();
        store
            .set_proxy_selection("p1", "Streaming", "sg-01")
            .unwrap();
        store.set_proxy_selection("p2", "Proxy", "us-01").unwrap();

        store.set_delay_ms("osaka-02", 55, 1_700_000_020).unwrap();
        store.set_delay_ms("osaka-02", 42, 1_700_000_030).unwrap();
        store.set_delay_ms("sg-01", 88, 1_700_000_035).unwrap();
    }

    let reopened = StateStore::open(&db_path).expect("state store reopen must succeed");
    assert_eq!(reopened.journal_mode().unwrap(), "wal");

    let p1_usage = reopened
        .get_profile_usage("p1")
        .unwrap()
        .expect("p1 usage must persist");
    assert_eq!(p1_usage.upload_bytes, 1_024);
    assert_eq!(p1_usage.download_bytes, 2_048);
    assert_eq!(p1_usage.total_bytes, Some(10_485_760));
    assert_eq!(reopened.list_profile_usages().unwrap().len(), 2);

    let p1_selections = reopened.get_proxy_selections("p1").unwrap();
    assert_eq!(
        p1_selections.get("Proxy").map(String::as_str),
        Some("osaka-02")
    );
    assert_eq!(
        p1_selections.get("Streaming").map(String::as_str),
        Some("sg-01")
    );

    let delays = reopened.get_delay_cache().unwrap();
    assert_eq!(delays.get("osaka-02").copied(), Some(42));
    assert_eq!(delays.get("sg-01").copied(), Some(88));

    reopened.remove_profile_metadata("p1").unwrap();
    assert!(reopened.get_profile_usage("p1").unwrap().is_none());
    assert!(reopened.get_proxy_selections("p1").unwrap().is_empty());
    assert!(reopened.get_profile_usage("p2").unwrap().is_some());
}

#[test]
fn config_manager_coordinates_layout_and_files() {
    let dir = tempfile::tempdir().expect("tempdir creation must succeed");
    let manager = ConfigManager::open(dir.path()).expect("config manager open must succeed");

    assert!(manager.profiles_dir().is_dir());
    assert!(manager.overrides_dir().is_dir());
    assert!(manager.runtime_dir().is_dir());

    assert_eq!(manager.load_syncable().unwrap(), SyncableConfig::default());
    assert_eq!(manager.load_local().unwrap(), LocalMachineConfig::default());

    let syncable = SyncableConfig {
        mixed_port: 9090,
        ..Default::default()
    };
    manager.save_syncable(&syncable).unwrap();
    assert_eq!(manager.load_syncable().unwrap().mixed_port, 9090);

    let local = LocalMachineConfig {
        auto_launch: true,
        ..Default::default()
    };
    manager.save_local(&local).unwrap();
    assert!(manager.load_local().unwrap().auto_launch);

    manager
        .write_profile_yaml("sub.yaml", "mixed-port: 7890\n")
        .unwrap();
    assert_eq!(
        manager.read_profile_yaml("sub.yaml").unwrap(),
        "mixed-port: 7890\n"
    );

    manager
        .write_override_file("global.merge.yaml", "allow-lan: true\n")
        .unwrap();
    assert_eq!(
        manager.read_override_file("global.merge.yaml").unwrap(),
        "allow-lan: true\n"
    );

    let store = manager.open_state_store().unwrap();
    assert_eq!(store.journal_mode().unwrap(), "wal");
}

#[test]
fn tun_config_validation_and_backwards_compatible_deserialization() {
    let legacy_toml = r#"
        schema_version = 1
        proxy_mode = "rule"
        mixed_port = 7897
        theme_mode = "system"
        locale = "zh-CN"
    "#;
    let legacy = SyncableConfig::from_toml_str(legacy_toml).expect("legacy settings must load");
    assert_eq!(legacy.tun, TunConfig::safe_defaults());
    assert_eq!(legacy.theme_seed_color, None);
    assert_eq!(legacy.default_delay_test_url, DEFAULT_DELAY_TEST_URL);

    let mut bad_stack = TunConfig::safe_defaults();
    bad_stack.stack = "wireguard".into();
    assert!(matches!(
        bad_stack.normalize_and_validate(),
        Err(ConfigError::InvalidField {
            field: "tun.stack",
            ..
        })
    ));

    let mut bad_mtu = TunConfig::safe_defaults();
    bad_mtu.mtu = 1279;
    assert!(matches!(
        bad_mtu.normalize_and_validate(),
        Err(ConfigError::InvalidField {
            field: "tun.mtu",
            ..
        })
    ));

    let bad_port = SyncableConfig {
        mixed_port: 0,
        ..Default::default()
    };
    assert!(matches!(
        bad_port.to_toml_string(),
        Err(ConfigError::InvalidField {
            field: "mixed_port",
            ..
        })
    ));

    let bad_url = SyncableConfig {
        default_delay_test_url: "   ".into(),
        ..Default::default()
    };
    assert!(matches!(
        bad_url.to_toml_string(),
        Err(ConfigError::InvalidField {
            field: "default_delay_test_url",
            ..
        })
    ));
}

#[test]
fn remove_profile_files_deletes_profile_and_overrides_and_ignores_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = ConfigManager::open(dir.path()).expect("open manager");

    manager
        .write_profile_yaml("p1.yaml", "mixed-port: 7897\n")
        .unwrap();
    manager
        .write_override_file("p1.merge.yaml", "allow-lan: true\n")
        .unwrap();
    manager
        .write_override_file("p1.script.js", "function main(c) { return c; }\n")
        .unwrap();

    let entry = ProfileEntry {
        id: "p1".into(),
        name: "Profile 1".into(),
        source: ProfileSource::Local,
        file_name: "p1.yaml".into(),
        merge_file_name: Some("p1.merge.yaml".into()),
        script_file_name: Some("p1.script.js".into()),
    };

    assert!(manager.profile_path("p1.yaml").unwrap().exists());
    assert!(manager.override_path("p1.merge.yaml").unwrap().exists());
    assert!(manager.override_path("p1.script.js").unwrap().exists());

    manager.remove_profile_files(&entry).unwrap();

    assert!(!manager.profile_path("p1.yaml").unwrap().exists());
    assert!(!manager.override_path("p1.merge.yaml").unwrap().exists());
    assert!(!manager.override_path("p1.script.js").unwrap().exists());

    manager.remove_profile_files(&entry).unwrap();
}

#[test]
fn remote_profile_options_defaults_and_validation() {
    let legacy_toml = r#"
        schema_version = 1
        [[profiles]]
        id = "sub1"
        name = "Legacy Sub"
        file_name = "sub1.yaml"
        [profiles.source]
        kind = "remote"
        url = "https://example.com/sub.yaml"
    "#;
    let cfg = SyncableConfig::from_toml_str(legacy_toml).expect("legacy remote profile loads");
    assert_eq!(cfg.profiles.len(), 1);
    match &cfg.profiles[0].source {
        ProfileSource::Remote {
            url,
            update_interval_mins,
            use_proxy,
            user_agent,
            timeout_secs,
            accept_invalid_certs,
        } => {
            assert_eq!(url, "https://example.com/sub.yaml");
            assert_eq!(*update_interval_mins, None);
            assert!(!*use_proxy);
            assert_eq!(*user_agent, None);
            assert_eq!(*timeout_secs, None);
            assert!(!*accept_invalid_certs);
        }
        other => panic!("expected Remote source, got {other:?}"),
    }

    for bad_timeout in [0u64, 301u64] {
        let mut bad = SyncableConfig::default();
        bad.profiles.push(ProfileEntry {
            id: "p1".into(),
            name: "Bad Timeout".into(),
            source: ProfileSource::Remote {
                url: "https://example.com/sub.yaml".into(),
                update_interval_mins: None,
                use_proxy: false,
                user_agent: None,
                timeout_secs: Some(bad_timeout),
                accept_invalid_certs: false,
            },
            file_name: "p1.yaml".into(),
            merge_file_name: None,
            script_file_name: None,
        });
        assert!(matches!(
            bad.to_toml_string(),
            Err(ConfigError::InvalidField {
                field: "profiles.source.timeout_secs",
                ..
            })
        ));

        let bad_toml = format!(
            r#"
            schema_version = 1
            [[profiles]]
            id = "p1"
            name = "Bad Timeout"
            file_name = "p1.yaml"
            [profiles.source]
            kind = "remote"
            url = "https://example.com/sub.yaml"
            timeout_secs = {bad_timeout}
        "#
        );
        assert!(matches!(
            SyncableConfig::from_toml_str(&bad_toml),
            Err(ConfigError::InvalidField {
                field: "profiles.source.timeout_secs",
                ..
            })
        ));
    }

    // Valid boundaries (1..=300) and accept_invalid_certs round-trip under v1 schema.
    assert_eq!(CURRENT_SYNCABLE_SCHEMA_VERSION, 1);
    for (boundary, allow_invalid) in [
        (verve_config::MIN_SUBSCRIPTION_TIMEOUT_SECS, false),
        (verve_config::MAX_SUBSCRIPTION_TIMEOUT_SECS, true),
    ] {
        let mut valid = SyncableConfig::default();
        valid.profiles.push(ProfileEntry {
            id: "p1".into(),
            name: "Boundary Sub".into(),
            source: ProfileSource::Remote {
                url: "https://example.com/sub.yaml".into(),
                update_interval_mins: None,
                use_proxy: false,
                user_agent: None,
                timeout_secs: Some(boundary),
                accept_invalid_certs: allow_invalid,
            },
            file_name: "p1.yaml".into(),
            merge_file_name: None,
            script_file_name: None,
        });
        let raw = valid.to_toml_string().expect("valid boundary serializes");
        let parsed = SyncableConfig::from_toml_str(&raw).expect("valid boundary parses");
        assert_eq!(parsed.schema_version, 1);
        assert!(matches!(
            parsed.profiles[0].source,
            ProfileSource::Remote {
                timeout_secs: Some(t),
                accept_invalid_certs,
                ..
            } if t == boundary && accept_invalid_certs == allow_invalid
        ));
    }
}

#[test]
fn config_manager_active_yaml_and_override_helpers_and_touch_usage() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = ConfigManager::open(dir.path()).expect("open manager");

    assert_eq!(manager.read_active_yaml().unwrap(), None);
    atomic_write_str(&manager.active_yaml_path(), "mixed-port: 7897\n").unwrap();
    assert_eq!(
        manager.read_active_yaml().unwrap().as_deref(),
        Some("mixed-port: 7897\n")
    );

    assert_eq!(
        manager.profile_file_path("p1.yaml").unwrap(),
        manager.profiles_dir().join("p1.yaml")
    );
    assert_eq!(
        manager
            .override_file_path(ConfigManager::GLOBAL_MERGE_FILE)
            .unwrap(),
        manager.overrides_dir().join("global.merge.yaml")
    );
    assert!(manager.profile_file_path("../bad.yaml").is_err());
    assert!(manager.override_file_path("../bad.js").is_err());

    manager
        .write_override_file(
            ConfigManager::GLOBAL_SCRIPT_FILE,
            "function main(c){return c;}",
        )
        .unwrap();
    assert!(
        manager
            .override_file_path(ConfigManager::GLOBAL_SCRIPT_FILE)
            .unwrap()
            .exists()
    );
    manager
        .remove_override_file(ConfigManager::GLOBAL_SCRIPT_FILE)
        .unwrap();
    assert!(
        !manager
            .override_file_path(ConfigManager::GLOBAL_SCRIPT_FILE)
            .unwrap()
            .exists()
    );
    manager
        .remove_override_file(ConfigManager::GLOBAL_SCRIPT_FILE)
        .unwrap();

    let store = manager.open_state_store().unwrap();
    let touched = store
        .touch_profile_updated_at("sub1", 1_700_000_000)
        .unwrap();
    assert_eq!(touched.upload_bytes, 0);
    assert_eq!(touched.download_bytes, 0);
    assert_eq!(touched.total_bytes, None);
    assert_eq!(touched.updated_at_unix_secs, 1_700_000_000);

    store
        .upsert_profile_usage(&ProfileUsage {
            profile_id: "sub1".into(),
            upload_bytes: 123,
            download_bytes: 456,
            total_bytes: Some(1000),
            expire_unix_secs: Some(2_000_000_000),
            updated_at_unix_secs: 1_700_000_001,
        })
        .unwrap();
    let preserved = store
        .touch_profile_updated_at("sub1", 1_700_000_500)
        .unwrap();
    assert_eq!(preserved.upload_bytes, 123);
    assert_eq!(preserved.download_bytes, 456);
    assert_eq!(preserved.total_bytes, Some(1000));
    assert_eq!(preserved.expire_unix_secs, Some(2_000_000_000));
    assert_eq!(preserved.updated_at_unix_secs, 1_700_000_500);
}

#[test]
fn dns_and_webdav_validation_and_log_cleanup() {
    let mut bad_dns = DnsConfig::safe_defaults();
    bad_dns.mode = "json".into();
    assert!(matches!(
        bad_dns.normalize_and_validate(),
        Err(ConfigError::InvalidField {
            field: "dns.mode",
            ..
        })
    ));

    let mut bad_enhanced = DnsConfig::safe_defaults();
    bad_enhanced.enhanced_mode = "magic".into();
    assert!(matches!(
        bad_enhanced.normalize_and_validate(),
        Err(ConfigError::InvalidField {
            field: "dns.enhanced_mode",
            ..
        })
    ));

    let mut bad_webdav = WebDavConfig {
        enabled: true,
        url: "ftp://example.com".into(),
        ..Default::default()
    };
    assert!(matches!(
        bad_webdav.normalize_and_validate(),
        Err(ConfigError::InvalidField {
            field: "webdav.url",
            ..
        })
    ));

    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    assert!(manager.logs_dir().is_dir());
    atomic_write_str(&manager.logs_dir().join("verve.log.2026-12-01"), "fresh\n").unwrap();
    assert_eq!(manager.cleanup_expired_logs(7).unwrap(), 0);
    assert_eq!(manager.cleanup_expired_logs(0).unwrap(), 0);
}

#[test]
fn hotkeys_validation_normalization_and_conflict_detection() {
    assert_eq!(
        normalize_hotkey_shortcut("alt + ctrl + v").unwrap(),
        "Ctrl+Alt+V"
    );
    assert_eq!(
        normalize_hotkey_shortcut("control+shift+f12").unwrap(),
        "Ctrl+Shift+F12"
    );
    assert_eq!(
        normalize_hotkey_shortcut("super+option+0").unwrap(),
        "Win+Alt+0"
    );
    assert_eq!(
        normalize_hotkey_shortcut("opt+spacebar").unwrap(),
        "Alt+Space"
    );
    assert_eq!(
        normalize_hotkey_shortcut("ctrl+bs").unwrap(),
        "Ctrl+Backspace"
    );
    assert_eq!(
        normalize_hotkey_shortcut("ctrl+pgdown").unwrap(),
        "Ctrl+PageDown"
    );
    assert_eq!(
        normalize_hotkey_shortcut("ctrl+arrowup").unwrap(),
        "Ctrl+Up"
    );
    assert_eq!(
        normalize_hotkey_shortcut("ctrl+shift+-").unwrap(),
        "Ctrl+Shift+Minus"
    );
    assert_eq!(
        normalize_hotkey_shortcut("ctrl+`").unwrap(),
        "Ctrl+Backquote"
    );
    assert_eq!(
        normalize_hotkey_shortcut("cmd+lbracket").unwrap(),
        "Win+BracketLeft"
    );
    assert_eq!(
        normalize_hotkey_shortcut("alt+backslash").unwrap(),
        "Alt+Backslash"
    );
    assert_eq!(
        normalize_hotkey_shortcut("ctrl+apostrophe").unwrap(),
        "Ctrl+Quote"
    );
    assert_eq!(
        normalize_hotkey_shortcut("ctrl+dot").unwrap(),
        "Ctrl+Period"
    );
    assert_eq!(normalize_hotkey_shortcut("ctrl+f13").unwrap(), "Ctrl+F13");
    assert_eq!(
        normalize_hotkey_shortcut("ctrl+shift+f24").unwrap(),
        "Ctrl+Shift+F24"
    );
    assert_eq!(normalize_hotkey_shortcut("ctrl+plus").unwrap(), "Ctrl+Plus");
    assert_eq!(normalize_hotkey_shortcut("ctrl++").unwrap(), "Ctrl+Plus");
    assert_eq!(
        normalize_hotkey_shortcut("ctrl+alt++").unwrap(),
        "Ctrl+Alt+Plus"
    );

    for bad in [
        "",
        "   ",
        "V",
        "F5",
        "Ctrl+Alt",
        "Ctrl+A+B",
        "Ctrl++V",
        "Ctrl+",
        "++",
        "Ctrl+++",
        "+V",
        "Ctrl+Ctrl+V",
        "Ctrl+Control+V",
        "Ctrl+F0",
        "Ctrl+F25",
        "Ctrl+F01",
        "Ctrl+Esc",
        "Win+Escape",
        "Ctrl+NotAKey",
    ] {
        assert!(
            normalize_hotkey_shortcut(bad).is_err(),
            "expected invalid hotkey `{bad}` to be rejected"
        );
    }

    let mut duplicate = HotkeysConfig {
        enabled: true,
        toggle_window: Some("Ctrl+Alt+V".into()),
        toggle_tun: Some("alt+control+v".into()),
        ..Default::default()
    };
    assert!(matches!(
        duplicate.normalize_and_validate(),
        Err(ConfigError::InvalidField {
            field: "hotkeys.toggle_tun",
            ..
        })
    ));

    let defaults = HotkeysConfig::default();
    assert!(!defaults.enabled);
    assert!(defaults.bindings().is_empty());
}

#[test]
fn external_controller_validation_enforces_socket_addr_secret_and_cors() {
    let mut defaults = ExternalControllerConfig::default();
    assert!(!defaults.enabled);
    assert_eq!(defaults.listen_addr, DEFAULT_EXTERNAL_CONTROLLER_ADDR);
    assert!(defaults.secret.is_empty());
    defaults.normalize_and_validate().unwrap();

    let mut empty_secret = ExternalControllerConfig {
        enabled: true,
        ..Default::default()
    };
    let err = empty_secret.normalize_and_validate().unwrap_err();
    assert!(matches!(
        err,
        ConfigError::InvalidField {
            field: "external_controller.secret",
            ..
        }
    ));

    for weak in [
        "short7",
        "aaaaaaaa",
        "00000000",
        "12345678",
        "password",
        " valid-but-padded ",
    ] {
        let mut cfg = ExternalControllerConfig {
            enabled: true,
            secret: weak.into(),
            ..Default::default()
        };
        let err = cfg.normalize_and_validate().unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::InvalidField {
                    field: "external_controller.secret",
                    ..
                }
            ),
            "expected weak secret `{weak}` to fail"
        );
        assert!(
            !err.to_string().contains(weak.trim()) || weak.trim().is_empty(),
            "error message must never echo secret value"
        );
    }

    for bad_addr in [
        "localhost:9090",
        "not-an-addr",
        "127.0.0.1:0",
        "[::1]:0",
        "999.0.0.1:9090",
    ] {
        let mut cfg = ExternalControllerConfig {
            enabled: false,
            listen_addr: bad_addr.into(),
            ..Default::default()
        };
        assert!(
            matches!(
                cfg.normalize_and_validate(),
                Err(ConfigError::InvalidField {
                    field: "external_controller.listen_addr",
                    ..
                })
            ),
            "expected bad listen_addr `{bad_addr}` to fail"
        );
    }

    let mut ipv6_ok = ExternalControllerConfig {
        enabled: true,
        listen_addr: " [::1]:9091 ".into(),
        secret: "v3rv3-s3cr3t-k3y!".into(),
        cors_allow_origins: vec!["*".into(), "https://metacubexd.pages.dev".into()],
        cors_allow_private_network: true,
    };
    ipv6_ok.normalize_and_validate().unwrap();
    assert_eq!(ipv6_ok.listen_addr, "[::1]:9091");

    let mut bad_cors = ipv6_ok;
    bad_cors.cors_allow_origins = vec!["ftp://bad.example".into()];
    assert!(matches!(
        bad_cors.normalize_and_validate(),
        Err(ConfigError::InvalidField {
            field: "external_controller.cors_allow_origins",
            ..
        })
    ));
}

#[test]
fn reorder_profiles_validates_permutation_and_persists_via_manager() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();

    let make_profile = |id: &str| ProfileEntry {
        id: id.into(),
        name: format!("Profile {id}"),
        source: ProfileSource::Local,
        file_name: format!("{id}.yaml"),
        merge_file_name: None,
        script_file_name: None,
    };

    let mut cfg = SyncableConfig {
        profiles: vec![make_profile("p1"), make_profile("p2"), make_profile("p3")],
        ..Default::default()
    };

    assert!(matches!(
        cfg.reorder_profiles(&["p1".into(), "p1".into(), "p2".into()]),
        Err(ConfigError::InvalidField {
            field: "ordered_ids",
            ..
        })
    ));
    assert!(matches!(
        cfg.reorder_profiles(&["p1".into(), "p2".into(), "ghost".into()]),
        Err(ConfigError::InvalidField {
            field: "ordered_ids",
            ..
        })
    ));
    assert!(matches!(
        cfg.reorder_profiles(&["p3".into(), "p1".into()]),
        Err(ConfigError::InvalidField {
            field: "ordered_ids",
            ..
        })
    ));

    manager.save_syncable(&cfg).unwrap();
    let reordered = manager
        .reorder_profiles(&["p3".into(), "p1".into(), "p2".into()])
        .unwrap();
    let ids: Vec<&str> = reordered.profiles.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, vec!["p3", "p1", "p2"]);

    let reloaded = manager.load_syncable().unwrap();
    let reloaded_ids: Vec<&str> = reloaded.profiles.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(reloaded_ids, vec!["p3", "p1", "p2"]);
}

#[test]
fn sanitization_redacts_secrets_passwords_passphrases_and_subscription_urls() {
    let syncable = SyncableConfig {
        profiles: vec![ProfileEntry {
            id: "sub1".into(),
            name: "Private Provider".into(),
            source: ProfileSource::Remote {
                url: "https://sub.secret-provider.example/link/abc?token=TOPSECRET123".into(),
                update_interval_mins: Some(60),
                use_proxy: false,
                user_agent: Some("Verve/0.0.6".into()),
                timeout_secs: Some(20),
                accept_invalid_certs: false,
            },
            file_name: "sub1.yaml".into(),
            merge_file_name: None,
            script_file_name: None,
        }],
        external_controller: ExternalControllerConfig {
            enabled: true,
            listen_addr: "127.0.0.1:9090".into(),
            secret: "super-secret-controller-token".into(),
            cors_allow_origins: vec!["https://dashboard.example".into()],
            cors_allow_private_network: false,
        },
        dns: DnsConfig {
            enabled: true,
            nameserver: vec!["https://user:dnspass@dns.example/query?token=dnstoken".into()],
            raw_yaml: "enable: true\nsecret: raw-yaml-secret\n".into(),
            ..Default::default()
        },
        default_delay_test_url: "https://probe:probepass@probe.example/204?key=secret".into(),
        ..Default::default()
    };

    let sanitized_sync_toml = syncable.to_sanitized_toml_string().unwrap();
    for forbidden in [
        "secret-provider.example",
        "TOPSECRET123",
        "super-secret-controller-token",
        "dnspass",
        "dnstoken",
        "raw-yaml-secret",
        "probepass",
    ] {
        assert!(
            !sanitized_sync_toml.contains(forbidden),
            "sanitized settings.toml leaked `{forbidden}`:\n{sanitized_sync_toml}"
        );
    }
    assert!(sanitized_sync_toml.contains(REDACTED_PLACEHOLDER));

    let local = LocalMachineConfig {
        webdav: WebDavConfig {
            enabled: true,
            url: "https://dav.private.example/remote.php/dav/files/alice".into(),
            username: "alice-secret-user".into(),
            password: "alice-app-password".into(),
            remote_dir: "/verve-backups".into(),
            backup_passphrase: "my-vault-passphrase".into(),
            auto_sync_interval_mins: Some(30),
            use_proxy: false,
        },
        ..Default::default()
    };

    let sanitized_local_toml = local.to_sanitized_toml_string().unwrap();
    for forbidden in [
        "dav.private.example",
        "alice-secret-user",
        "alice-app-password",
        "my-vault-passphrase",
    ] {
        assert!(
            !sanitized_local_toml.contains(forbidden),
            "sanitized local.toml leaked `{forbidden}`:\n{sanitized_local_toml}"
        );
    }
    assert!(sanitized_local_toml.contains("/verve-backups"));
    assert!(sanitized_local_toml.contains(REDACTED_PLACEHOLDER));

    let active_yaml = "\
mixed-port: 7897
secret: ctrl-secret-xyz
proxies:
  - name: node-a
    type: vless
    server: jp.example.com
    port: 443
    uuid: 11111111-2222-3333-4444-555555555555
    password: proxy-pass-value
    reality-opts:
      public-key: pubkey-value
      short-id: deadbeef
proxy-providers:
  provider1:
    type: http
    url: https://provider.example/sub?token=provider-token
    headers:
      Authorization: Bearer hdr-bearer-token
";
    let scrubbed = sanitize_yaml_secrets(active_yaml);
    for forbidden in [
        "ctrl-secret-xyz",
        "11111111-2222-3333-4444-555555555555",
        "proxy-pass-value",
        "pubkey-value",
        "deadbeef",
        "provider.example",
        "provider-token",
        "hdr-bearer-token",
    ] {
        assert!(
            !scrubbed.contains(forbidden),
            "sanitized YAML leaked `{forbidden}`:\n{scrubbed}"
        );
    }
    assert!(scrubbed.contains("mixed-port: 7897"));
    assert!(scrubbed.contains("node-a"));
}

#[test]
fn state_store_remove_proxy_selection_deletes_single_group() {
    let dir = tempfile::tempdir().unwrap();
    let store = StateStore::open(&dir.path().join("state.db")).unwrap();

    store.set_proxy_selection("p1", "Auto", "tokyo-01").unwrap();
    store
        .set_proxy_selection("p1", "Streaming", "sg-01")
        .unwrap();
    store.remove_proxy_selection("p1", "Auto").unwrap();

    let selections = store.get_proxy_selections("p1").unwrap();
    assert!(!selections.contains_key("Auto"));
    assert_eq!(
        selections.get("Streaming").map(String::as_str),
        Some("sg-01")
    );

    store.remove_proxy_selection("p1", "NonExistent").unwrap();
}

#[test]
fn tun_and_dns_defaults_include_ncsi_safe_filters_and_preserve_legacy_toml_compat() {
    let tun = TunConfig::default();
    assert_eq!(tun.mtu, 1500);
    assert_eq!(tun.dns_hijack, vec!["any:53", "tcp://any:53"]);
    assert!(tun.auto_route);

    let dns = DnsConfig::safe_defaults();
    for expected_filter in [
        "*.lan",
        "*.local",
        "localhost.ptlogin2.qq.com",
        "dns.msftncsi.com",
        "www.msftconnecttest.com",
        "+.msftconnecttest.com",
        "+.msftncsi.com",
        "+.pool.ntp.org",
        "+.stun.*.*",
        "+.stun.*.*.*",
    ] {
        assert!(
            dns.fake_ip_filter.iter().any(|f| f == expected_filter),
            "missing fake-ip-filter entry `{expected_filter}`"
        );
    }

    assert!(DEFAULT_DNS_RAW_YAML.contains("respect-rules: false"));
    assert!(DEFAULT_DNS_RAW_YAML.contains("use-hosts: true"));
    assert!(DEFAULT_DNS_RAW_YAML.contains("use-system-hosts: true"));
    assert!(DEFAULT_DNS_RAW_YAML.contains("proxy-server-nameserver:"));
    assert!(DEFAULT_DNS_RAW_YAML.contains("tls://223.5.5.5:853"));
    assert!(DEFAULT_DNS_RAW_YAML.contains("dns.msftncsi.com"));
    assert!(!dns.respect_rules);
    assert!(dns.fallback.is_empty());

    // Backward compatibility: legacy settings.toml with minimal fields still parses cleanly.
    let legacy_toml = r#"
schema_version = 1
mixed_port = 7897
allow_lan = false
proxy_mode = "rule"
"#;
    let parsed = SyncableConfig::from_toml_str(legacy_toml).expect("legacy TOML must parse");
    assert_eq!(parsed.tun.mtu, 1500);
    assert_eq!(parsed.tun.dns_hijack, vec!["any:53", "tcp://any:53"]);
    assert!(
        parsed
            .dns
            .fake_ip_filter
            .iter()
            .any(|f| f == "www.msftconnecttest.com")
    );
}

#[test]
fn state_store_handles_u64_above_i64_max_without_error() {
    let dir = tempfile::tempdir().unwrap();
    let store = StateStore::open(&dir.path().join("state.db")).unwrap();

    store
        .upsert_profile_usage(&ProfileUsage {
            profile_id: "unlimited".into(),
            upload_bytes: u64::MAX,
            download_bytes: (i64::MAX as u64) + 42,
            total_bytes: Some(u64::MAX),
            expire_unix_secs: None,
            updated_at_unix_secs: 1_700_000_000,
        })
        .expect("large u64 usage values must not fail SQLite write");

    let saved = store.get_profile_usage("unlimited").unwrap().unwrap();
    assert_eq!(saved.upload_bytes, i64::MAX as u64);
    assert_eq!(saved.download_bytes, i64::MAX as u64);
    assert_eq!(saved.total_bytes, None);
}

#[test]
fn file_name_validation_rejects_windows_reserved_illegal_chars_and_overlong() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();

    let overlong = format!("{}.yaml", "a".repeat(252));
    for bad in [
        "CON",
        "con.yaml",
        "NUL.yaml",
        "PRN.merge.yaml",
        "AUX.js",
        "COM1.yaml",
        "lpt9.yaml",
        "foo:bar.yaml",
        "bad<name>.yaml",
        "bad|name.yaml",
        "bad?name.yaml",
        "bad*name.yaml",
        "bad\"name.yaml",
        "trailing-dot.yaml.",
        "ctrl\x07.yaml",
        overlong.as_str(),
    ] {
        assert!(
            manager.profile_path(bad).is_err(),
            "expected unsafe file name `{bad}` to be rejected"
        );
    }
    assert!(manager.profile_path("console.yaml").is_ok());
    assert!(manager.profile_path("com10.yaml").is_ok());
}

#[test]
fn duplicate_profiles_quick_rules_and_controller_port_conflict_are_rejected() {
    let make_profile = |id: &str, file: &str| ProfileEntry {
        id: id.into(),
        name: format!("Profile {id}"),
        source: ProfileSource::Local,
        file_name: file.into(),
        merge_file_name: None,
        script_file_name: None,
    };

    let mut dup_id = SyncableConfig {
        profiles: vec![make_profile("p1", "a.yaml"), make_profile("p1", "b.yaml")],
        ..Default::default()
    };
    assert!(matches!(
        dup_id.normalize_and_validate(),
        Err(ConfigError::InvalidField {
            field: "profiles.id",
            ..
        })
    ));

    let mut dup_file = SyncableConfig {
        profiles: vec![
            make_profile("p1", "Same.yaml"),
            make_profile("p2", "same.yaml"),
        ],
        ..Default::default()
    };
    assert!(matches!(
        dup_file.normalize_and_validate(),
        Err(ConfigError::InvalidField {
            field: "profiles.file_name",
            ..
        })
    ));

    for bad_rule in [
        "",
        "DOMAIN,example.com\nDOMAIN,evil.com,DIRECT",
        "INVALID_NO_COMMA",
        "DOMAIN,,DIRECT",
        "MATCH,DIRECT",
        "FINAL,PROXY",
    ] {
        let mut cfg = SyncableConfig {
            quick_rules: vec![bad_rule.into()],
            ..Default::default()
        };
        assert!(
            matches!(
                cfg.normalize_and_validate(),
                Err(ConfigError::InvalidField {
                    field: "quick_rules",
                    ..
                })
            ),
            "expected bad quick rule `{bad_rule}` to fail"
        );
    }

    let mut port_conflict = SyncableConfig {
        mixed_port: 9090,
        external_controller: ExternalControllerConfig {
            enabled: true,
            listen_addr: "127.0.0.1:9090".into(),
            secret: "verve-strong-secret-9090".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(matches!(
        port_conflict.normalize_and_validate(),
        Err(ConfigError::InvalidField {
            field: "external_controller.listen_addr",
            ..
        })
    ));
}

#[test]
fn dns_validates_default_nameserver_and_cidr_and_local_validates_tun_interface() {
    let mut bad_cidr = DnsConfig::safe_defaults();
    bad_cidr.fake_ip_range = "198.18.0.1/33".into();
    assert!(matches!(
        bad_cidr.normalize_and_validate(),
        Err(ConfigError::InvalidField {
            field: "dns.fake_ip_range",
            ..
        })
    ));

    let mut bad_ns = DnsConfig::safe_defaults();
    bad_ns.default_nameserver = vec!["https://dns.google/dns-query".into()];
    assert!(matches!(
        bad_ns.normalize_and_validate(),
        Err(ConfigError::InvalidField {
            field: "dns.default_nameserver",
            ..
        })
    ));

    let mut good_ns = DnsConfig::safe_defaults();
    good_ns.default_nameserver = vec![
        "223.5.5.5".into(),
        "119.29.29.29:53".into(),
        "tls://1.1.1.1:853".into(),
        "https://1.1.1.1/dns-query".into(),
        "[2400:3200::1]:53".into(),
        "system".into(),
    ];
    good_ns.normalize_and_validate().unwrap();

    for bad_iface in ["bad iface", "eth/0", "tun:0", "a".repeat(80).as_str()] {
        let mut local = LocalMachineConfig {
            tun_interface_name: Some(bad_iface.into()),
            ..Default::default()
        };
        assert!(
            matches!(
                local.normalize_and_validate(),
                Err(ConfigError::InvalidField {
                    field: "tun_interface_name",
                    ..
                })
            ),
            "expected bad tun_interface_name `{bad_iface}` to fail"
        );
    }
}

#[test]
fn sanitize_redacts_extended_yaml_keys_and_url_path_tokens() {
    let yaml = "\
authentication:
  - user1:superpass1
proxies:
  - name: wg1
    type: wireguard
    pre-shared-key: wg-psk-secret-1
    preshared-key: wg-psk-secret-2
    protocol-param: ssr-proto-secret
    tls:
      key: tls-private-key-val
dns:
  nameserver:
    - https://dns.nextdns.io/a1b2c3
    - https://sub.example.com/link/AbCdEf123456
    - https://sub.example.com/api/v1/0123456789abcdef0123456789abcdef/clash.yaml
";
    let scrubbed = sanitize_yaml_secrets(yaml);
    for forbidden in [
        "superpass1",
        "wg-psk-secret-1",
        "wg-psk-secret-2",
        "ssr-proto-secret",
        "tls-private-key-val",
        "a1b2c3",
        "AbCdEf123456",
        "0123456789abcdef0123456789abcdef",
    ] {
        assert!(
            !scrubbed.contains(forbidden),
            "sanitized YAML leaked `{forbidden}`:\n{scrubbed}"
        );
    }
    assert!(scrubbed.contains("dns.nextdns.io/<REDACTED>"));
    assert!(scrubbed.contains("sub.example.com/link/<REDACTED>"));
    assert!(scrubbed.contains("sub.example.com/api/v1/<REDACTED>/clash.yaml"));
}

#[test]
fn sniffer_mode_and_find_process_mode_v1_compat_and_downgrade() {
    use verve_config::{
        CURRENT_SYNCABLE_SCHEMA_VERSION, DEFAULT_FIND_PROCESS_MODE, DEFAULT_SNIFFER_SKIP_DOMAINS,
        SnifferMode,
    };

    assert_eq!(CURRENT_SYNCABLE_SCHEMA_VERSION, 1);
    assert_eq!(DEFAULT_FIND_PROCESS_MODE, "strict");
    assert_eq!(
        DEFAULT_SNIFFER_SKIP_DOMAINS,
        [
            "Mijia Cloud",
            "dlg.io.mi.com",
            "+.push.apple.com",
            "+.oray.com",
            "+.sunlogin.net",
        ]
    );

    // 1. Legacy v1 settings.toml without `sniffer_mode` or `find_process_mode`:
    //    `dns.sniffer_enabled = true` -> effective `On`, `false` -> effective `Auto`.
    let legacy_on =
        SyncableConfig::from_toml_str("schema_version = 1\n[dns]\nsniffer_enabled = true\n")
            .expect("legacy sniffer on parses");
    assert_eq!(legacy_on.sniffer_mode, None);
    assert_eq!(legacy_on.effective_sniffer_mode(), SnifferMode::On);
    assert_eq!(legacy_on.find_process_mode, "strict");

    let legacy_off =
        SyncableConfig::from_toml_str("schema_version = 1\n[dns]\nsniffer_enabled = false\n")
            .expect("legacy sniffer off parses");
    assert_eq!(legacy_off.sniffer_mode, None);
    assert_eq!(legacy_off.effective_sniffer_mode(), SnifferMode::Auto);

    // 2. Setting `sniffer_mode` mirrors `dns.sniffer_enabled` on save for downgrade safety.
    let mut cfg = SyncableConfig::default();
    cfg.set_sniffer_mode(SnifferMode::On);
    cfg.find_process_mode = " ALWAYS ".into();
    let toml_on = cfg.to_toml_string().expect("serialize on");
    let reloaded_on = SyncableConfig::from_toml_str(&toml_on).expect("reload on");
    assert_eq!(reloaded_on.sniffer_mode, Some(SnifferMode::On));
    assert!(reloaded_on.dns.sniffer_enabled);
    assert_eq!(reloaded_on.effective_sniffer_mode(), SnifferMode::On);
    assert_eq!(reloaded_on.find_process_mode, "always");

    cfg.set_sniffer_mode(SnifferMode::Off);
    cfg.find_process_mode = "Off".into();
    let toml_off = cfg.to_toml_string().expect("serialize off");
    let reloaded_off = SyncableConfig::from_toml_str(&toml_off).expect("reload off");
    assert_eq!(reloaded_off.sniffer_mode, Some(SnifferMode::Off));
    assert!(!reloaded_off.dns.sniffer_enabled);
    assert_eq!(reloaded_off.effective_sniffer_mode(), SnifferMode::Off);
    assert_eq!(reloaded_off.find_process_mode, "off");

    cfg.set_sniffer_mode(SnifferMode::Auto);
    let toml_auto = cfg.to_toml_string().expect("serialize auto");
    let reloaded_auto = SyncableConfig::from_toml_str(&toml_auto).expect("reload auto");
    assert_eq!(reloaded_auto.sniffer_mode, Some(SnifferMode::Auto));
    assert!(!reloaded_auto.dns.sniffer_enabled);
    assert_eq!(reloaded_auto.effective_sniffer_mode(), SnifferMode::Auto);

    // 3. Invalid `find_process_mode` is rejected.
    let bad =
        SyncableConfig::from_toml_str("schema_version = 1\nfind_process_mode = \"invalid\"\n");
    assert!(matches!(
        bad,
        Err(ConfigError::InvalidField {
            field: "find_process_mode",
            ..
        })
    ));
}

#[test]
fn geo_auto_update_interval_days_defaults_and_validates_v1_compat() {
    use verve_config::{
        ALLOWED_GEO_AUTO_UPDATE_INTERVAL_DAYS, CURRENT_SYNCABLE_SCHEMA_VERSION,
        DEFAULT_GEO_AUTO_UPDATE_INTERVAL_DAYS,
    };

    assert_eq!(CURRENT_SYNCABLE_SCHEMA_VERSION, 1);
    assert_eq!(DEFAULT_GEO_AUTO_UPDATE_INTERVAL_DAYS, 7);
    assert_eq!(ALLOWED_GEO_AUTO_UPDATE_INTERVAL_DAYS, [0, 3, 7, 14, 30]);

    // Legacy v1 settings.toml without `geo_auto_update_interval_days` defaults to 7.
    let legacy = SyncableConfig::from_toml_str("schema_version = 1\n").expect("legacy parses");
    assert_eq!(legacy.geo_auto_update_interval_days, 7);

    for days in ALLOWED_GEO_AUTO_UPDATE_INTERVAL_DAYS {
        let cfg = SyncableConfig {
            geo_auto_update_interval_days: days,
            ..Default::default()
        };
        let toml = cfg.to_toml_string().expect("serialize");
        let reloaded = SyncableConfig::from_toml_str(&toml).expect("reload");
        assert_eq!(reloaded.geo_auto_update_interval_days, days);
    }

    let bad =
        SyncableConfig::from_toml_str("schema_version = 1\ngeo_auto_update_interval_days = 5\n");
    assert!(matches!(
        bad,
        Err(ConfigError::InvalidField {
            field: "geo_auto_update_interval_days",
            ..
        })
    ));
}

#[test]
fn paused_quick_rules_round_trip_without_changing_the_legacy_string_list() {
    let mut paused = verve_config::QuickRule::from("DOMAIN,paused.example,DIRECT");
    paused.enabled = false;
    let cfg = SyncableConfig {
        quick_rules: vec![
            "DOMAIN,a.example,DIRECT".into(),
            paused,
            "DOMAIN,b.example,REJECT".into(),
        ],
        ..Default::default()
    };
    let raw = cfg.to_toml_string().unwrap();
    let legacy: toml::Value = toml::from_str(&raw).unwrap();
    let rules = legacy["quick_rules"].as_array().unwrap();
    assert_eq!(
        rules
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect::<Vec<_>>(),
        ["DOMAIN,a.example,DIRECT", "DOMAIN,b.example,REJECT"]
    );
    assert_eq!(
        SyncableConfig::from_toml_str(&raw).unwrap().quick_rules,
        cfg.quick_rules
    );
}

#[test]
fn legacy_quick_rule_ids_survive_reordering_and_notes_stay_out_of_diagnostics() {
    let raw = r#"quick_rules = ["domain , a.example , DIRECT", "DOMAIN,b.example,DIRECT"]"#;
    let mut cfg = SyncableConfig::from_toml_str(raw).unwrap();
    let first_id = cfg.quick_rules[0].id.clone();
    assert_eq!(
        cfg.quick_rules,
        SyncableConfig::from_toml_str(raw).unwrap().quick_rules
    );
    assert_ne!(first_id, cfg.quick_rules[1].id);
    cfg.quick_rules[0].note = "private comment".into();
    assert!(
        !cfg.to_sanitized_toml_string()
            .unwrap()
            .contains("private comment")
    );
    let mut doc = cfg
        .to_toml_string()
        .unwrap()
        .parse::<toml::Table>()
        .unwrap();
    doc.get_mut("quick_rules")
        .unwrap()
        .as_array_mut()
        .unwrap()
        .reverse();
    let mut reordered = SyncableConfig::from_toml_str(&toml::to_string(&doc).unwrap()).unwrap();
    assert_eq!(reordered.quick_rules[1].id, first_id);
    assert_eq!(reordered.quick_rules[1].note, "private comment");
    assert!(reordered.quick_rules[0].note.is_empty());
    reordered.quick_rules[1].enabled = false;
    let paused = SyncableConfig::from_toml_str(&reordered.to_toml_string().unwrap()).unwrap();
    assert_eq!(paused.quick_rules, reordered.quick_rules);
    reordered.quick_rules[0].id = first_id;
    assert!(reordered.to_toml_string().is_err());
}

#[test]
fn quick_rule_notes_are_bounded_single_lines() {
    use verve_config::QuickRule;
    assert_eq!(QuickRule::normalize_note("  临时  ").unwrap(), "临时");
    assert!(QuickRule::normalize_note(&"例".repeat(120)).is_ok());
    for value in ["a\nb", "a\rb", "a\u{2028}b", &"例".repeat(121)] {
        assert!(QuickRule::normalize_note(value).is_err());
    }
}
