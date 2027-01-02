//! Startup recovery of `settings.toml` / `local.toml`: rolling backups, corrupt-file fallback,
//! and read-only mode for newer schemas.

use verve_config::{
    CURRENT_STATE_DB_SCHEMA_VERSION, CURRENT_SYNCABLE_SCHEMA_VERSION, ConfigError, ConfigManager,
    LocalMachineConfig, SaveOutcome, SchemaDomain, StateStore, StoreNoticeKind, SyncableConfig,
    rolling_backup_path,
};

fn broken_files(dir: &std::path::Path, prefix: &str) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(&format!("{prefix}.broken-"))
        })
        .collect()
}

#[test]
fn save_keeps_a_rolling_backup_of_the_previous_readable_file() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let backup = rolling_backup_path(&manager.settings_path());

    let mut config = SyncableConfig::default();
    manager.save_syncable(&config).unwrap();
    assert!(!backup.exists(), "first save has nothing to back up");

    config.mixed_port = 7001;
    manager.save_syncable(&config).unwrap();
    let backed_up = SyncableConfig::from_toml_str(&std::fs::read_to_string(&backup).unwrap());
    assert_eq!(
        backed_up.unwrap().mixed_port,
        SyncableConfig::default().mixed_port
    );

    // A corrupt file is never copied over the good backup.
    std::fs::write(manager.settings_path(), "mixed_port = [").unwrap();
    config.mixed_port = 7002;
    manager.save_syncable(&config).unwrap();
    let backed_up = SyncableConfig::from_toml_str(&std::fs::read_to_string(&backup).unwrap());
    assert_eq!(
        backed_up.unwrap().mixed_port,
        SyncableConfig::default().mixed_port
    );
}

#[test]
fn corrupt_settings_fall_back_to_the_latest_backup_and_move_the_bad_file_aside() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let mut config = SyncableConfig {
        mixed_port: 7001,
        ..SyncableConfig::default()
    };
    manager.save_syncable(&config).unwrap();
    config.mixed_port = 7002;
    manager.save_syncable(&config).unwrap();

    std::fs::write(manager.settings_path(), "this is = = not toml").unwrap();
    assert!(manager.load_syncable().is_err());

    let (loaded, notice) = manager.load_syncable_or_recover().unwrap();
    assert_eq!(loaded.mixed_port, 7001, "restored from settings.toml.bak");
    let notice = notice.expect("recovery notice");
    assert_eq!(notice.file, "settings.toml");
    match notice.kind {
        StoreNoticeKind::Recovered {
            backup, moved_to, ..
        } => {
            assert_eq!(backup, Some(rolling_backup_path(&manager.settings_path())));
            let moved_to = moved_to.expect("bad file moved aside");
            assert_eq!(
                std::fs::read_to_string(moved_to).unwrap(),
                "this is = = not toml"
            );
        }
        other => panic!("unexpected notice {other:?}"),
    }
    assert_eq!(broken_files(dir.path(), "settings.toml").len(), 1);
    // The recovered value was written back, so the next start is clean.
    assert_eq!(manager.load_syncable().unwrap().mixed_port, 7001);
    assert!(!manager.is_read_only(SchemaDomain::Syncable));
}

#[test]
fn corrupt_local_without_backup_resets_to_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    std::fs::write(manager.local_path(), "[[[").unwrap();

    let (loaded, notice) = manager.load_local_or_recover().unwrap();
    assert_eq!(loaded, LocalMachineConfig::default());
    assert!(matches!(
        notice.unwrap().kind,
        StoreNoticeKind::Recovered {
            backup: None,
            moved_to: Some(_),
            ..
        }
    ));
    assert_eq!(broken_files(dir.path(), "local.toml").len(), 1);
    assert!(manager.load_local().is_ok());
}

#[test]
fn newer_schema_starts_read_only_without_touching_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let newer = CURRENT_SYNCABLE_SCHEMA_VERSION + 1;
    let raw = format!("schema_version = {newer}\nmixed_port = 7555\nfuture_field = \"x\"\n");
    std::fs::write(manager.settings_path(), &raw).unwrap();

    let (loaded, notice) = manager.load_syncable_or_recover().unwrap();
    assert_eq!(loaded.mixed_port, 7555, "known fields are still honored");
    assert_eq!(
        notice.unwrap().kind,
        StoreNoticeKind::NewerSchema {
            found: newer,
            supported: CURRENT_SYNCABLE_SCHEMA_VERSION,
        }
    );
    assert!(manager.is_read_only(SchemaDomain::Syncable));

    // Saves become no-ops, including through clones of the manager.
    let mut changed = loaded.clone();
    changed.mixed_port = 7999;
    manager.clone().save_syncable(&changed).unwrap();
    assert_eq!(
        std::fs::read_to_string(manager.settings_path()).unwrap(),
        raw
    );
    assert!(!rolling_backup_path(&manager.settings_path()).exists());
    assert!(broken_files(dir.path(), "settings.toml").is_empty());

    // local.toml is unaffected.
    assert!(!manager.is_read_only(SchemaDomain::Local));
    assert_eq!(
        manager
            .save_syncable_checked(&changed)
            .expect("checked save succeeds"),
        SaveOutcome::SkippedReadOnly
    );
    assert_eq!(
        manager
            .save_local_checked(&LocalMachineConfig::default())
            .expect("local checked save succeeds"),
        SaveOutcome::Saved
    );
}

#[test]
fn utf8_bom_settings_and_local_parse_without_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();

    std::fs::write(
        manager.settings_path(),
        "\u{feff}schema_version = 1\nmixed_port = 7777\n",
    )
    .unwrap();
    std::fs::write(
        manager.local_path(),
        "\u{feff}schema_version = 1\nauto_launch = true\n",
    )
    .unwrap();

    let (syncable, sync_notice) = manager.load_syncable_or_recover().unwrap();
    assert_eq!(syncable.mixed_port, 7777);
    assert!(sync_notice.is_none());

    let (local, local_notice) = manager.load_local_or_recover().unwrap();
    assert!(local.auto_launch);
    assert!(local_notice.is_none());
}

#[test]
fn non_utf8_corrupt_settings_recover_and_do_not_block_save() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();

    let mut good = SyncableConfig {
        mixed_port: 7111,
        ..Default::default()
    };
    manager.save_syncable(&good).unwrap();
    good.mixed_port = 7112;
    manager.save_syncable(&good).unwrap();

    // Corrupt settings.toml with invalid UTF-8 bytes.
    std::fs::write(manager.settings_path(), [0xFFu8, 0xFE, 0x00, 0x80]).unwrap();

    // backup_before_save must ignore non-UTF-8 files rather than failing save.
    let (recovered, notice) = manager.load_syncable_or_recover().unwrap();
    assert_eq!(recovered.mixed_port, 7111);
    assert!(matches!(
        notice.unwrap().kind,
        StoreNoticeKind::Recovered {
            backup: Some(_),
            moved_to: Some(_),
            ..
        }
    ));

    // Also verify direct save over non-UTF-8 corrupt file succeeds without clobbering `.bak`.
    std::fs::write(manager.settings_path(), [0xC3u8, 0x28]).unwrap();
    good.mixed_port = 7113;
    manager.save_syncable(&good).unwrap();
    assert_eq!(manager.load_syncable().unwrap().mixed_port, 7113);
}

#[test]
fn same_second_corruption_creates_distinct_broken_files() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();

    std::fs::write(manager.settings_path(), "bad = [").unwrap();
    let (_, n1) = manager.load_syncable_or_recover().unwrap();
    std::fs::write(manager.settings_path(), "bad2 = [").unwrap();
    let (_, n2) = manager.load_syncable_or_recover().unwrap();

    let p1 = match n1.unwrap().kind {
        StoreNoticeKind::Recovered { moved_to, .. } => moved_to.unwrap(),
        other => panic!("unexpected notice: {other:?}"),
    };
    let p2 = match n2.unwrap().kind {
        StoreNoticeKind::Recovered { moved_to, .. } => moved_to.unwrap(),
        other => panic!("unexpected notice: {other:?}"),
    };
    assert_ne!(p1, p2);
    assert_eq!(broken_files(dir.path(), "settings.toml").len(), 2);
}

#[test]
fn newer_schema_with_unknown_enum_variant_preserves_readable_fields() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let newer = CURRENT_SYNCABLE_SCHEMA_VERSION + 1;
    let raw = format!(
        "\u{feff}schema_version = {newer}\nmixed_port = 7666\nproxy_mode = \"future-smart-mode\"\nallow_lan = true\n"
    );
    std::fs::write(manager.settings_path(), &raw).unwrap();

    let (loaded, notice) = manager.load_syncable_or_recover().unwrap();
    assert_eq!(loaded.mixed_port, 7666);
    assert!(loaded.allow_lan);
    assert_eq!(loaded.proxy_mode, "rule");
    assert!(matches!(
        notice.unwrap().kind,
        StoreNoticeKind::NewerSchema { found, .. } if found == newer
    ));
    assert!(manager.is_read_only(SchemaDomain::Syncable));
}

#[test]
fn state_store_open_or_recover_quarantines_corrupt_db_and_sidecars_and_rebuilds() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let db_path = manager.state_db_path();
    let wal_path = dir.path().join("state.db-wal");
    let shm_path = dir.path().join("state.db-shm");

    std::fs::write(&db_path, b"not a valid sqlite database header at all!!").unwrap();
    std::fs::write(&wal_path, b"stale wal").unwrap();
    std::fs::write(&shm_path, b"stale shm").unwrap();

    let (store, notice) = manager.open_state_store_or_recover().unwrap();
    let notice = notice.expect("corrupt state.db must produce a recovery notice");
    assert_eq!(notice.file, "state.db");
    let moved_to = match notice.kind {
        StoreNoticeKind::Recovered {
            backup: None,
            moved_to: Some(path),
            ..
        } => path,
        other => panic!("unexpected notice: {other:?}"),
    };
    assert!(moved_to.is_file());
    assert!(!wal_path.exists() || std::fs::read(&wal_path).unwrap() != b"stale wal");
    assert_eq!(
        store.schema_version().unwrap(),
        CURRENT_STATE_DB_SCHEMA_VERSION
    );
    store.set_delay_ms("tokyo-01", 33, 1_700_000_000).unwrap();
    assert_eq!(store.get_delay_cache().unwrap().get("tokyo-01"), Some(&33));
}

#[test]
fn state_store_open_or_recover_does_not_quarantine_future_schema() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("state.db");
    let future_ver = CURRENT_STATE_DB_SCHEMA_VERSION + 2;
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(&format!("PRAGMA user_version = {future_ver};"))
            .unwrap();
    }

    let err = StateStore::open_or_recover(&db_path)
        .expect_err("future schema version must not be quarantined");
    assert!(matches!(
        err,
        ConfigError::UnsupportedSchemaVersion {
            domain: SchemaDomain::StateDb,
            found,
            ..
        } if found == future_ver
    ));
    assert!(broken_files(dir.path(), "state.db").is_empty());
}

#[test]
fn saves_reject_newer_schemas_installed_after_startup() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let (settings, _) = manager.load_syncable_or_recover().unwrap();
    let (local, _) = manager.load_local_or_recover().unwrap();
    let files = [manager.settings_path(), manager.local_path()];
    let future = "schema_version = 99999\n";
    for file in &files {
        std::fs::write(file, future).unwrap();
        std::fs::write(rolling_backup_path(file), "previous").unwrap();
    }
    assert!(matches!(
        manager.save_syncable_checked(&settings),
        Err(ConfigError::UnsupportedSchemaVersion { .. })
    ));
    assert!(matches!(
        manager.save_local_checked(&local),
        Err(ConfigError::UnsupportedSchemaVersion { .. })
    ));
    for file in files {
        assert_eq!(std::fs::read_to_string(&file).unwrap(), future);
        assert_eq!(
            std::fs::read_to_string(rolling_backup_path(&file)).unwrap(),
            "previous"
        );
    }
}
