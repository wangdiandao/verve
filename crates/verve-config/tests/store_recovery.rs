//! Startup recovery of `settings.toml` / `local.toml`: rolling backups, corrupt-file fallback,
//! and read-only mode for newer schemas.

use verve_config::{
    CURRENT_SYNCABLE_SCHEMA_VERSION, ConfigManager, LocalMachineConfig, SchemaDomain,
    StoreNoticeKind, SyncableConfig, rolling_backup_path,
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
    manager.save_local(&LocalMachineConfig::default()).unwrap();
}
