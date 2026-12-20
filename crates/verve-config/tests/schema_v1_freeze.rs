//! Regression guards for the v1 persistence freeze policy and additive `state.db` `kv_meta` table.

use std::path::Path;

use rusqlite::params;
use verve_config::{
    CURRENT_LOCAL_SCHEMA_VERSION, CURRENT_SCHEMA_VERSION, CURRENT_STATE_DB_SCHEMA_VERSION,
    CURRENT_SYNCABLE_SCHEMA_VERSION, ConfigError, KV_META_SUB_HTTP_PREFIX, LocalMachineConfig,
    MAX_KV_META_VALUE_BYTES, ProfileUsage, SchemaDomain, StateStore, SyncableConfig,
    backup_path_for_version,
};

/// Seeds an authentic pre-`kv_meta` v1 `state.db` (`PRAGMA user_version = 1`, baseline tables
/// and 1 `schema_migrations` row, without `kv_meta`).
fn seed_legacy_v1_state_db_without_kv_meta(path: &Path) {
    let conn = rusqlite::Connection::open(path).expect("open raw sqlite db");
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE profile_usage (
             profile_id TEXT PRIMARY KEY,
             upload_bytes INTEGER NOT NULL,
             download_bytes INTEGER NOT NULL,
             total_bytes INTEGER,
             expire_unix_secs INTEGER,
             updated_at_unix_secs INTEGER NOT NULL
         );
         CREATE TABLE proxy_selections (
             profile_id TEXT NOT NULL,
             group_name TEXT NOT NULL,
             node_name TEXT NOT NULL,
             PRIMARY KEY (profile_id, group_name)
         );
         CREATE TABLE delay_cache (
             node_name TEXT PRIMARY KEY,
             delay_ms INTEGER NOT NULL,
             tested_at_unix_secs INTEGER NOT NULL
         );
         CREATE TABLE schema_migrations (
             version INTEGER PRIMARY KEY,
             description TEXT NOT NULL,
             applied_at_unix_secs INTEGER NOT NULL
         );
         INSERT INTO schema_migrations (version, description, applied_at_unix_secs)
         VALUES (1, 'v1 baseline runtime metadata schema', 1700000000);
         PRAGMA user_version = 1;",
    )
    .expect("create legacy v1 schema without kv_meta");

    conn.execute(
        "INSERT INTO profile_usage (profile_id, upload_bytes, download_bytes, total_bytes, expire_unix_secs, updated_at_unix_secs)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params!["p-legacy", 1024i64, 2048i64, 10_240i64, 1_900_000_000i64, 1_700_000_100i64],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO proxy_selections (profile_id, group_name, node_name) VALUES (?1, ?2, ?3)",
        params!["p-legacy", "Proxy", "sg-01"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO delay_cache (node_name, delay_ms, tested_at_unix_secs) VALUES (?1, ?2, ?3)",
        params!["sg-01", 62i64, 1_700_000_200i64],
    )
    .unwrap();

    let kv_meta_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'kv_meta'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(kv_meta_exists, 0);
}

#[test]
fn all_persistence_schema_versions_remain_frozen_at_v1() {
    assert_eq!(CURRENT_SYNCABLE_SCHEMA_VERSION, 1);
    assert_eq!(CURRENT_LOCAL_SCHEMA_VERSION, 1);
    assert_eq!(CURRENT_STATE_DB_SCHEMA_VERSION, 1);
    assert_eq!(CURRENT_SCHEMA_VERSION, 1);
}

#[test]
fn legacy_v1_state_db_without_kv_meta_auto_creates_table_without_bumping_version_or_backing_up() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("state.db");
    seed_legacy_v1_state_db_without_kv_meta(&db_path);

    let (store, report) = StateStore::open_with_report(&db_path).unwrap();
    assert!(!report.migrated);
    assert_eq!(report.domain, SchemaDomain::StateDb);
    assert_eq!(report.original_version, 1);
    assert_eq!(report.target_version, 1);
    assert_eq!(report.backup_path, None);
    assert!(!backup_path_for_version(&db_path, 0).exists());
    assert!(!backup_path_for_version(&db_path, 1).exists());

    assert_eq!(store.schema_version().unwrap(), 1);
    let migrations = store.applied_migrations().unwrap();
    assert_eq!(migrations.len(), 1);
    assert_eq!(migrations[0].version, 1);

    // Pre-existing rows remain intact, and delay_cache timestamps are readable via the new API.
    let usage = store
        .get_profile_usage("p-legacy")
        .unwrap()
        .expect("existing profile_usage must survive");
    assert_eq!(usage.upload_bytes, 1024);
    assert_eq!(usage.download_bytes, 2048);
    assert_eq!(
        store
            .get_proxy_selections("p-legacy")
            .unwrap()
            .get("Proxy")
            .map(String::as_str),
        Some("sg-01")
    );
    let delay_entries = store.get_delay_cache_entries().unwrap();
    assert_eq!(
        delay_entries.get("sg-01").copied(),
        Some((62, 1_700_000_200))
    );

    // `kv_meta` is immediately usable on the upgraded-in-place v1 database.
    assert_eq!(store.get_kv_meta("geo:last_checked").unwrap(), None);
    store
        .set_kv_meta("geo:last_checked", "1700000300", 1_700_000_300)
        .unwrap();
    assert_eq!(
        store.get_kv_meta("geo:last_checked").unwrap(),
        Some(("1700000300".to_owned(), 1_700_000_300))
    );

    // Reopening again stays idempotent with no version bump or extra migration rows.
    drop(store);
    let (reopened, report_2) = StateStore::open_with_report(&db_path).unwrap();
    assert!(!report_2.migrated);
    assert_eq!(report_2.backup_path, None);
    assert_eq!(reopened.schema_version().unwrap(), 1);
    assert_eq!(reopened.applied_migrations().unwrap().len(), 1);
    assert_eq!(
        reopened.get_kv_meta("geo:last_checked").unwrap(),
        Some(("1700000300".to_owned(), 1_700_000_300))
    );
}

#[test]
fn kv_meta_crud_size_cap_prefix_delete_and_profile_cascade() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("state.db");
    let (store, report) = StateStore::open_with_report(&db_path).unwrap();
    assert!(!report.migrated);
    assert_eq!(store.schema_version().unwrap(), 1);

    // Basic get/set/upsert/delete.
    assert_eq!(store.get_kv_meta("webdav:last_sync").unwrap(), None);
    store
        .set_kv_meta("webdav:last_sync", "ok-1", 1_700_001_000)
        .unwrap();
    assert_eq!(
        store.get_kv_meta("webdav:last_sync").unwrap(),
        Some(("ok-1".to_owned(), 1_700_001_000))
    );
    store
        .set_kv_meta("webdav:last_sync", "ok-2", 1_700_002_000)
        .unwrap();
    assert_eq!(
        store.get_kv_meta("webdav:last_sync").unwrap(),
        Some(("ok-2".to_owned(), 1_700_002_000))
    );
    store.delete_kv_meta("webdav:last_sync").unwrap();
    assert_eq!(store.get_kv_meta("webdav:last_sync").unwrap(), None);

    // Exact 4 KiB boundary succeeds; 4 KiB + 1 byte is rejected; blank keys are rejected.
    let exact_cap = "a".repeat(MAX_KV_META_VALUE_BYTES);
    store
        .set_kv_meta("service:receipt", &exact_cap, 1_700_003_000)
        .unwrap();
    assert_eq!(
        store.get_kv_meta("service:receipt").unwrap(),
        Some((exact_cap, 1_700_003_000))
    );

    let over_cap = "b".repeat(MAX_KV_META_VALUE_BYTES + 1);
    let err = store
        .set_kv_meta("service:receipt", &over_cap, 1_700_003_001)
        .unwrap_err();
    assert!(matches!(
        err,
        ConfigError::InvalidField {
            field: "kv_meta.value",
            ..
        }
    ));

    let multibyte_over_cap = "中".repeat((MAX_KV_META_VALUE_BYTES / 3) + 1);
    assert!(multibyte_over_cap.len() > MAX_KV_META_VALUE_BYTES);
    assert!(matches!(
        store.set_kv_meta("service:receipt", &multibyte_over_cap, 1_700_003_002),
        Err(ConfigError::InvalidField {
            field: "kv_meta.value",
            ..
        })
    ));

    for blank_key in ["", "   ", "\t\n"] {
        assert!(matches!(
            store.set_kv_meta(blank_key, "x", 1_700_003_003),
            Err(ConfigError::InvalidField {
                field: "kv_meta.key",
                ..
            })
        ));
    }

    // Prefix deletion is exact, case-sensitive, immune to SQL LIKE wildcards, and rejects empty prefix.
    assert!(matches!(
        store.delete_kv_meta_prefix(""),
        Err(ConfigError::InvalidField {
            field: "kv_meta.prefix",
            ..
        })
    ));
    store.set_kv_meta("geo:last_checked", "1", 10).unwrap();
    store.set_kv_meta("geo:last_result", "ok", 10).unwrap();
    store.set_kv_meta("GEO:upper", "keep", 10).unwrap();
    store.set_kv_meta("a%b_1", "del", 10).unwrap();
    store.set_kv_meta("axby1", "keep", 10).unwrap();

    assert_eq!(store.delete_kv_meta_prefix("geo:").unwrap(), 2);
    assert_eq!(store.get_kv_meta("geo:last_checked").unwrap(), None);
    assert_eq!(store.get_kv_meta("geo:last_result").unwrap(), None);
    assert!(store.get_kv_meta("GEO:upper").unwrap().is_some());

    assert_eq!(store.delete_kv_meta_prefix("a%b_").unwrap(), 1);
    assert_eq!(store.get_kv_meta("a%b_1").unwrap(), None);
    assert!(store.get_kv_meta("axby1").unwrap().is_some());

    // `remove_profile_metadata` deletes `profile_usage`, `proxy_selections`, and `sub_http:<id>`
    // in the same transaction without disturbing other profiles or namespaces.
    let sub_a_key = format!("{KV_META_SUB_HTTP_PREFIX}prof-a");
    let sub_b_key = format!("{KV_META_SUB_HTTP_PREFIX}prof-b");
    store
        .upsert_profile_usage(&ProfileUsage {
            profile_id: "prof-a".into(),
            upload_bytes: 100,
            download_bytes: 200,
            total_bytes: Some(1000),
            expire_unix_secs: None,
            updated_at_unix_secs: 1_700_004_000,
        })
        .unwrap();
    store
        .set_proxy_selection("prof-a", "Proxy", "jp-01")
        .unwrap();
    store
        .set_kv_meta(&sub_a_key, r#"{"etag":"\"v1\""}"#, 1_700_004_000)
        .unwrap();
    store
        .set_kv_meta(&sub_b_key, r#"{"etag":"\"v2\""}"#, 1_700_004_000)
        .unwrap();

    store.remove_profile_metadata("prof-a").unwrap();
    assert_eq!(store.get_profile_usage("prof-a").unwrap(), None);
    assert!(store.get_proxy_selections("prof-a").unwrap().is_empty());
    assert_eq!(store.get_kv_meta(&sub_a_key).unwrap(), None);
    assert!(store.get_kv_meta(&sub_b_key).unwrap().is_some());
    assert!(store.get_kv_meta("service:receipt").unwrap().is_some());

    // `get_delay_cache_entries` returns both delay_ms and tested_at_unix_secs.
    store.set_delay_ms("hk-01", 34, 1_700_005_000).unwrap();
    store.set_delay_ms("us-01", 180, 1_700_005_010).unwrap();
    let entries = store.get_delay_cache_entries().unwrap();
    assert_eq!(entries.get("hk-01").copied(), Some((34, 1_700_005_000)));
    assert_eq!(entries.get("us-01").copied(), Some((180, 1_700_005_010)));
}

#[test]
fn settings_and_local_v1_tolerate_missing_and_unknown_additive_fields_round_trip() {
    // Older v1 files with minimal fields deserialize with defaults and stay at v1.
    let (minimal_sync, minimal_sync_report) =
        SyncableConfig::from_toml_str_with_report("schema_version = 1\n").unwrap();
    assert!(!minimal_sync_report.migrated);
    assert_eq!(minimal_sync.schema_version, 1);
    assert_eq!(minimal_sync, SyncableConfig::default());

    let (minimal_local, minimal_local_report) =
        LocalMachineConfig::from_toml_str_with_report("schema_version = 1\n").unwrap();
    assert!(!minimal_local_report.migrated);
    assert_eq!(minimal_local.schema_version, 1);
    assert_eq!(minimal_local, LocalMachineConfig::default());

    // Newer v1 files containing unknown additive fields deserialize cleanly without failing.
    let settings_with_unknown = r#"
schema_version = 1
proxy_mode = "rule"
mixed_port = 7897
sniffer_mode = "auto"
find_process_mode = "strict"
geo_auto_update_interval_days = 7
future_scalar_flag = true

[tun]
stack = "mixed"
future_tun_option = "ignored"

[dns]
enabled = true
future_dns_flag = 42

[future_nested_section]
key = "value"

[[profiles]]
id = "p1"
name = "Test"
file_name = "p1.yaml"
future_profile_tag = "experimental"

[profiles.source]
kind = "local"
"#;

    let (syncable, sync_report) =
        SyncableConfig::from_toml_str_with_report(settings_with_unknown).unwrap();
    assert!(!sync_report.migrated);
    assert_eq!(syncable.schema_version, 1);
    assert_eq!(syncable.mixed_port, 7897);
    assert_eq!(syncable.tun.stack, "mixed");
    assert!(syncable.dns.enabled);
    assert_eq!(syncable.profiles.len(), 1);
    assert_eq!(syncable.profiles[0].id, "p1");

    let syncable_rt = SyncableConfig::from_toml_str(&syncable.to_toml_string().unwrap()).unwrap();
    assert_eq!(syncable_rt, syncable);

    let local_with_unknown = r#"
schema_version = 1
service_mode_enabled = true
terminal_shell = "pwsh"
future_local_flag = "ignored"

[webdav]
enabled = false
future_webdav_hint = 123

[future_local_table]
enabled = true
"#;

    let (local, local_report) =
        LocalMachineConfig::from_toml_str_with_report(local_with_unknown).unwrap();
    assert!(!local_report.migrated);
    assert_eq!(local.schema_version, 1);
    assert!(local.service_mode_enabled);

    let local_rt = LocalMachineConfig::from_toml_str(&local.to_toml_string().unwrap()).unwrap();
    assert_eq!(local_rt, local);
}
