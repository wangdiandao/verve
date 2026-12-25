use std::path::Path;

use rusqlite::params;
use verve_config::{
    CURRENT_LOCAL_SCHEMA_VERSION, CURRENT_STATE_DB_SCHEMA_VERSION, CURRENT_SYNCABLE_SCHEMA_VERSION,
    ConfigError, ConfigManager, DEFAULT_DELAY_TEST_TIMEOUT_MS, DEFAULT_DELAY_TEST_URL,
    DEFAULT_EXTERNAL_CONTROLLER_ADDR, DEFAULT_LOG_RETENTION_DAYS, DnsConfig,
    ExternalControllerConfig, HotkeysConfig, LocalMachineConfig, ProfileSource, SchemaDomain,
    StateStore, SyncableConfig, TunConfig, WebDavConfig, backup_path_for_version,
};

/// Golden fixture for Verve 0.0.1 pre-versioned `settings.toml` (omits `schema_version`, i.e. v0).
const SETTINGS_0_0_1_V0: &str = r#"
proxy_mode = "global"
mixed_port = 7890
allow_lan = true
log_level = "warn"
system_proxy_enabled = true
system_proxy_bypass = ["localhost", "127.0.0.1/8"]
tun_enabled = false
active_profile_id = "sub-001"
global_merge_enabled = true
global_script_enabled = false
quick_rules = ["DOMAIN-SUFFIX,example.org,DIRECT"]
theme_mode = "dark"
locale = "en_us"

[[profiles]]
id = "sub-001"
name = "Early Subscription"
file_name = "sub-001.yaml"
merge_file_name = "sub-001.merge.yaml"

[profiles.source]
kind = "remote"
url = "https://example.org/v001.yaml"
update_interval_mins = 120
"#;

/// Golden fixture for Verve 0.0.1 pre-versioned `local.toml` (explicit `schema_version = 0`).
const LOCAL_0_0_1_V0: &str = r#"
schema_version = 0
mihomo_binary_path = "C:\\Program Files\\Verve\\mihomo.exe"
service_mode_enabled = true
tun_interface_name = "  verve-tun0  "
auto_launch = true
window_width = 1280
window_height = 800
"#;

/// Golden fixture for Verve 0.0.3 `settings.toml` (adds `tun`, `theme_seed_color`, `default_delay_test_url`).
const SETTINGS_0_0_3: &str = r#"
schema_version = 1
proxy_mode = "rule"
mixed_port = 7897
allow_lan = false
log_level = "info"
system_proxy_enabled = true
system_proxy_bypass = ["127.*", "10.*", "192.168.*"]
tun_enabled = true
active_profile_id = "p003"
global_merge_enabled = false
global_script_enabled = false
quick_rules = []
theme_mode = "system"
theme_seed_color = 4280191231
locale = "zh-CN"
default_delay_test_url = "https://cp.cloudflare.com/generate_204"

[tun]
stack = "gvisor"
auto_route = true
strict_route = false
dns_hijack = ["any:53"]
mtu = 1500
route_exclude_address = ["192.168.0.0/16"]

[[profiles]]
id = "p003"
name = "Profile 0.0.3"
file_name = "p003.yaml"

[profiles.source]
kind = "local"
"#;

/// Golden fixture for Verve 0.0.4 `settings.toml` (adds Remote `use_proxy`, `user_agent`, `timeout_secs`).
const SETTINGS_0_0_4: &str = r#"
schema_version = 1
proxy_mode = "rule"
mixed_port = 7897
allow_lan = true
log_level = "debug"
system_proxy_enabled = false
system_proxy_bypass = []
tun_enabled = true
active_profile_id = "p004"
global_merge_enabled = true
global_script_enabled = true
quick_rules = ["PROCESS-NAME,curl.exe,Proxy"]
theme_mode = "light"
locale = "en-US"
default_delay_test_url = "http://www.gstatic.com/generate_204"

[tun]
stack = "mixed"
auto_route = true
strict_route = true
dns_hijack = ["any:53"]
mtu = 9000
route_exclude_address = []

[[profiles]]
id = "p004"
name = "Profile 0.0.4"
file_name = "p004.yaml"
merge_file_name = "p004.merge.yaml"
script_file_name = "p004.script.js"

[profiles.source]
kind = "remote"
url = "https://example.com/sub-004.yaml"
update_interval_mins = 60
use_proxy = true
user_agent = "Verve/0.0.4"
timeout_secs = 25
"#;

/// Golden fixture for Verve 0.0.5 `settings.toml` (adds `ipv6`, `dns`, `unified_delay`, `auto_close_connections`, `log_retention_days`, delay timeout).
const SETTINGS_0_0_5: &str = r#"
schema_version = 1
proxy_mode = "rule"
mixed_port = 17897
allow_lan = false
ipv6 = true
log_level = "warning"
system_proxy_enabled = true
system_proxy_bypass = ["localhost"]
tun_enabled = false
active_profile_id = "p005"
global_merge_enabled = false
global_script_enabled = false
quick_rules = ["DOMAIN,api.github.com,Proxy"]
theme_mode = "dark"
theme_seed_color = 4278217322
locale = "zh-CN"
default_delay_test_url = "http://www.gstatic.com/generate_204"
default_delay_test_timeout_ms = 3500
unified_delay = true
auto_close_connections = true
log_retention_days = 14

[tun]
stack = "system"
auto_route = true
strict_route = true
dns_hijack = ["any:53"]
mtu = 9000
route_exclude_address = ["10.0.0.0/8"]

[dns]
enabled = true
mode = "form"
enhanced_mode = "fake-ip"
fake_ip_range = "198.18.0.1/16"
fake_ip_filter = ["*.lan", "*.local"]
default_nameserver = ["223.5.5.5"]
nameserver = ["https://doh.pub/dns-query"]
direct_nameserver = ["119.29.29.29"]
fallback = ["https://1.1.1.1/dns-query"]
raw_yaml = "enable: true\n"

[dns.hosts]
"dev.local" = "127.0.0.1"

[[profiles]]
id = "p005"
name = "Profile 0.0.5"
file_name = "p005.yaml"

[profiles.source]
kind = "local"
"#;

/// Golden fixture for Verve 0.0.5 `local.toml` (adds `silent_start` and `webdav`).
const LOCAL_0_0_5: &str = r#"
schema_version = 1
service_mode_enabled = true
tun_interface_name = "verve0"
auto_launch = true
silent_start = true
window_width = 1440
window_height = 900

[webdav]
enabled = true
url = "https://dav.example.com/remote.php/dav/files/verve"
username = "verve"
password = "app-password-005"
remote_dir = "/verve-backups"
backup_passphrase = "vault-passphrase-005"
auto_sync_interval_mins = 120
"#;

/// Golden fixture for Verve 0.0.6 `settings.toml` (adds `hotkeys`, `external_controller`, `confirm_on_exit`).
const SETTINGS_0_0_6: &str = r#"
schema_version = 1
proxy_mode = "rule"
mixed_port = 7897
allow_lan = false
ipv6 = true
log_level = "info"
system_proxy_enabled = false
system_proxy_bypass = []
tun_enabled = true
active_profile_id = "p006-a"
global_merge_enabled = false
global_script_enabled = false
quick_rules = []
theme_mode = "system"
locale = "en-US"
default_delay_test_url = "http://www.gstatic.com/generate_204"
default_delay_test_timeout_ms = 5000
unified_delay = true
auto_close_connections = true
log_retention_days = 7
confirm_on_exit = true

[hotkeys]
enabled = true
toggle_window = "Ctrl+Alt+V"
toggle_system_proxy = "Ctrl+Shift+P"
toggle_tun = "Win+Alt+T"
cycle_proxy_mode = "Ctrl+Alt+M"
restart_kernel = "Ctrl+Alt+R"

[external_controller]
enabled = true
listen_addr = "127.0.0.1:9090"
secret = "verve-006-strong-secret"
cors_allow_origins = ["https://metacubexd.pages.dev"]
cors_allow_private_network = true

[[profiles]]
id = "p006-a"
name = "First Profile"
file_name = "p006-a.yaml"

[profiles.source]
kind = "local"

[[profiles]]
id = "p006-b"
name = "Second Profile"
file_name = "p006-b.yaml"

[profiles.source]
kind = "local"
"#;

/// Creates an authentic `0.0.1`–`0.0.5` legacy `state.db` on disk with `PRAGMA user_version = 0`,
/// no `schema_migrations` table, and populated `profile_usage`, `proxy_selections`, and `delay_cache` rows.
fn seed_legacy_v0_state_db(path: &Path) {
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
         );",
    )
    .expect("create legacy v0 schema");

    conn.execute(
        "INSERT INTO profile_usage (profile_id, upload_bytes, download_bytes, total_bytes, expire_unix_secs, updated_at_unix_secs)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params!["sub-001", 4096i64, 8192i64, 1_048_576i64, 1_900_000_000i64, 1_700_000_000i64],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO proxy_selections (profile_id, group_name, node_name) VALUES (?1, ?2, ?3)",
        params!["sub-001", "Proxy", "tokyo-01"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO delay_cache (node_name, delay_ms, tested_at_unix_secs) VALUES (?1, ?2, ?3)",
        params!["tokyo-01", 48i64, 1_700_000_050i64],
    )
    .unwrap();

    // Confirm legacy DB indeed has user_version == 0 before migration.
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 0);
}

#[test]
fn golden_0_0_1_v0_settings_and_local_migrate_with_atomic_backup_and_idempotency() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();

    std::fs::write(manager.settings_path(), SETTINGS_0_0_1_V0).unwrap();
    std::fs::write(manager.local_path(), LOCAL_0_0_1_V0).unwrap();

    // First load migrates v0 -> v1 and creates atomic `.v0.bak` backups.
    let (syncable, sync_report) = manager.load_syncable_with_report().unwrap();
    assert!(sync_report.migrated);
    assert_eq!(sync_report.domain, SchemaDomain::Syncable);
    assert_eq!(sync_report.original_version, 0);
    assert_eq!(sync_report.target_version, CURRENT_SYNCABLE_SCHEMA_VERSION);
    let sync_backup = backup_path_for_version(&manager.settings_path(), 0);
    assert_eq!(
        sync_report.backup_path.as_deref(),
        Some(sync_backup.as_path())
    );
    assert_eq!(
        std::fs::read_to_string(&sync_backup).unwrap(),
        SETTINGS_0_0_1_V0
    );

    // Verify lossless preservation of all 0.0.1 fields + clean defaults for newer fields.
    assert_eq!(syncable.schema_version, CURRENT_SYNCABLE_SCHEMA_VERSION);
    assert_eq!(syncable.proxy_mode, "global");
    assert_eq!(syncable.mixed_port, 7890);
    assert!(syncable.allow_lan);
    assert_eq!(syncable.log_level, "warning");
    assert!(syncable.system_proxy_enabled);
    assert_eq!(
        syncable.system_proxy_bypass,
        vec!["localhost", "127.0.0.1/8"]
    );
    assert_eq!(syncable.active_profile_id.as_deref(), Some("sub-001"));
    assert_eq!(syncable.locale, "en-US");
    assert_eq!(syncable.tun, TunConfig::safe_defaults());
    assert_eq!(syncable.dns, DnsConfig::safe_defaults());
    assert_eq!(syncable.default_delay_test_url, DEFAULT_DELAY_TEST_URL);
    assert_eq!(
        syncable.default_delay_test_timeout_ms,
        DEFAULT_DELAY_TEST_TIMEOUT_MS
    );
    assert_eq!(syncable.log_retention_days, DEFAULT_LOG_RETENTION_DAYS);
    assert_eq!(syncable.hotkeys, HotkeysConfig::default());
    assert_eq!(
        syncable.external_controller,
        ExternalControllerConfig::default()
    );
    assert!(!syncable.confirm_on_exit);
    assert_eq!(syncable.profiles.len(), 1);
    assert!(matches!(
        &syncable.profiles[0].source,
        ProfileSource::Remote {
            url,
            update_interval_mins: Some(120),
            use_proxy: false,
            user_agent: None,
            timeout_secs: None,
            accept_invalid_certs: false,
        } if url == "https://example.org/v001.yaml"
    ));

    // Local v0 -> v1 migration + backup.
    let (local, local_report) = manager.load_local_with_report().unwrap();
    assert!(local_report.migrated);
    assert_eq!(local_report.domain, SchemaDomain::Local);
    assert_eq!(local_report.original_version, 0);
    assert_eq!(local_report.target_version, CURRENT_LOCAL_SCHEMA_VERSION);
    let local_backup = backup_path_for_version(&manager.local_path(), 0);
    assert_eq!(
        local_report.backup_path.as_deref(),
        Some(local_backup.as_path())
    );
    assert_eq!(
        std::fs::read_to_string(&local_backup).unwrap(),
        LOCAL_0_0_1_V0
    );
    assert_eq!(local.schema_version, CURRENT_LOCAL_SCHEMA_VERSION);
    assert!(local.service_mode_enabled);
    assert_eq!(local.tun_interface_name.as_deref(), Some("verve-tun0"));
    assert!(local.auto_launch);
    assert!(!local.silent_start);
    assert!(local.auto_check_updates);
    assert_eq!(local.skipped_update_version, None);
    assert_eq!(local.webdav, WebDavConfig::default());
    assert_eq!(local.window_width, Some(1280));
    assert_eq!(local.window_height, Some(800));

    // Round-trip idempotency: second load does NOT re-migrate or rewrite backup.
    let (syncable_2, sync_report_2) = manager.load_syncable_with_report().unwrap();
    assert!(!sync_report_2.migrated);
    assert_eq!(sync_report_2.backup_path, None);
    assert_eq!(syncable_2, syncable);

    let (local_2, local_report_2) = manager.load_local_with_report().unwrap();
    assert!(!local_report_2.migrated);
    assert_eq!(local_report_2.backup_path, None);
    assert_eq!(local_2, local);
}

#[test]
fn golden_0_0_3_0_0_4_0_0_5_and_0_0_6_configs_load_losslessly_and_round_trip() {
    // 0.0.3 settings.toml
    let (cfg_003, rep_003) = SyncableConfig::from_toml_str_with_report(SETTINGS_0_0_3).unwrap();
    assert!(!rep_003.migrated);
    assert_eq!(cfg_003.tun.stack, "gvisor");
    assert_eq!(cfg_003.tun.mtu, 1500);
    assert_eq!(cfg_003.theme_seed_color, Some(4_280_191_231));
    assert_eq!(
        cfg_003.default_delay_test_url,
        "https://cp.cloudflare.com/generate_204"
    );
    assert_eq!(cfg_003.hotkeys, HotkeysConfig::default());
    assert!(!cfg_003.external_controller.enabled);
    assert_eq!(
        cfg_003.external_controller.listen_addr,
        DEFAULT_EXTERNAL_CONTROLLER_ADDR
    );
    assert!(!cfg_003.confirm_on_exit);
    let rt_003 = SyncableConfig::from_toml_str(&cfg_003.to_toml_string().unwrap()).unwrap();
    assert_eq!(rt_003, cfg_003);

    // 0.0.4 settings.toml
    let (cfg_004, rep_004) = SyncableConfig::from_toml_str_with_report(SETTINGS_0_0_4).unwrap();
    assert!(!rep_004.migrated);
    assert!(cfg_004.global_merge_enabled);
    assert!(cfg_004.global_script_enabled);
    assert_eq!(
        cfg_004.effective_quick_rules(None),
        vec!["PROCESS-NAME,curl.exe,Proxy"]
    );
    assert!(matches!(
        &cfg_004.profiles[0].source,
        ProfileSource::Remote {
            url,
            update_interval_mins: Some(60),
            use_proxy: true,
            user_agent: Some(ua),
            timeout_secs: Some(25),
            accept_invalid_certs: false,
        } if url == "https://example.com/sub-004.yaml" && ua == "Verve/0.0.4"
    ));
    let rt_004 = SyncableConfig::from_toml_str(&cfg_004.to_toml_string().unwrap()).unwrap();
    assert_eq!(rt_004, cfg_004);

    // 0.0.5 settings.toml & local.toml
    let (cfg_005, rep_005) = SyncableConfig::from_toml_str_with_report(SETTINGS_0_0_5).unwrap();
    assert!(!rep_005.migrated);
    assert!(cfg_005.ipv6);
    assert!(cfg_005.unified_delay);
    assert!(cfg_005.auto_close_connections);
    assert_eq!(cfg_005.default_delay_test_timeout_ms, 3500);
    assert_eq!(cfg_005.log_retention_days, 14);
    assert!(cfg_005.dns.enabled);
    assert_eq!(
        cfg_005.dns.hosts.get("dev.local").map(String::as_str),
        Some("127.0.0.1")
    );
    let rt_005 = SyncableConfig::from_toml_str(&cfg_005.to_toml_string().unwrap()).unwrap();
    assert_eq!(rt_005, cfg_005);

    let (local_005, local_rep_005) =
        LocalMachineConfig::from_toml_str_with_report(LOCAL_0_0_5).unwrap();
    assert!(!local_rep_005.migrated);
    assert!(local_005.silent_start);
    assert!(local_005.webdav.enabled);
    assert_eq!(local_005.webdav.username, "verve");
    assert_eq!(local_005.webdav.auto_sync_interval_mins, Some(120));
    let rt_local_005 =
        LocalMachineConfig::from_toml_str(&local_005.to_toml_string().unwrap()).unwrap();
    assert_eq!(rt_local_005, local_005);

    // 0.0.6 settings.toml
    let (cfg_006, rep_006) = SyncableConfig::from_toml_str_with_report(SETTINGS_0_0_6).unwrap();
    assert!(!rep_006.migrated);
    assert!(cfg_006.confirm_on_exit);
    assert!(cfg_006.hotkeys.enabled);
    assert_eq!(cfg_006.hotkeys.bindings().len(), 5);
    assert!(cfg_006.external_controller.enabled);
    assert_eq!(cfg_006.external_controller.listen_addr, "127.0.0.1:9090");
    assert_eq!(
        cfg_006.external_controller.secret,
        "verve-006-strong-secret"
    );
    assert!(cfg_006.external_controller.cors_allow_private_network);
    let rt_006 = SyncableConfig::from_toml_str(&cfg_006.to_toml_string().unwrap()).unwrap();
    assert_eq!(rt_006, cfg_006);
}

#[test]
fn golden_legacy_v0_state_db_migrates_transactionally_with_backup_and_preserves_rows() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();
    let db_path = manager.state_db_path();

    // Seed authentic 0.0.1-0.0.5 state.db (user_version = 0, populated data, WAL mode).
    seed_legacy_v0_state_db(&db_path);

    // Open through StateStore: should create state.db.v0.bak and migrate 0 -> 1 losslessly.
    let (store, report) = manager.open_state_store_with_report().unwrap();
    assert!(report.migrated);
    assert_eq!(report.domain, SchemaDomain::StateDb);
    assert_eq!(report.original_version, 0);
    assert_eq!(report.target_version, CURRENT_STATE_DB_SCHEMA_VERSION);
    let expected_backup = backup_path_for_version(&db_path, 0);
    assert_eq!(
        report.backup_path.as_deref(),
        Some(expected_backup.as_path())
    );
    assert!(expected_backup.is_file());

    // Verify migrated DB has user_version == 1, WAL mode, schema_migrations audit row, and all legacy data.
    assert_eq!(
        store.schema_version().unwrap(),
        CURRENT_STATE_DB_SCHEMA_VERSION
    );
    assert_eq!(store.journal_mode().unwrap(), "wal");
    let migrations = store.applied_migrations().unwrap();
    assert_eq!(migrations.len(), 1);
    assert_eq!(migrations[0].version, 1);

    let usage = store
        .get_profile_usage("sub-001")
        .unwrap()
        .expect("legacy profile_usage row must survive migration");
    assert_eq!(usage.upload_bytes, 4096);
    assert_eq!(usage.download_bytes, 8192);
    assert_eq!(usage.total_bytes, Some(1_048_576));
    assert_eq!(
        store
            .get_proxy_selections("sub-001")
            .unwrap()
            .get("Proxy")
            .map(String::as_str),
        Some("tokyo-01")
    );
    assert_eq!(
        store.get_delay_cache().unwrap().get("tokyo-01").copied(),
        Some(48)
    );

    // Verify the `.v0.bak` backup is a valid standalone SQLite database at user_version == 0 containing legacy data.
    {
        let bak_conn = rusqlite::Connection::open(&expected_backup).unwrap();
        let bak_ver: i64 = bak_conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(bak_ver, 0);
        let bak_node: String = bak_conn
            .query_row(
                "SELECT node_name FROM proxy_selections WHERE profile_id = 'sub-001' AND group_name = 'Proxy'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(bak_node, "tokyo-01");
    }

    drop(store);

    // Round-trip idempotency: reopening migrated state.db does NOT re-migrate.
    let (reopened, report_2) = manager.open_state_store_with_report().unwrap();
    assert!(!report_2.migrated);
    assert_eq!(report_2.original_version, CURRENT_STATE_DB_SCHEMA_VERSION);
    assert_eq!(report_2.backup_path, None);
    assert_eq!(
        reopened.schema_version().unwrap(),
        CURRENT_STATE_DB_SCHEMA_VERSION
    );
    assert_eq!(reopened.applied_migrations().unwrap().len(), 1);
}

#[test]
fn fresh_state_db_initializes_at_v1_without_creating_backup() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("state.db");

    let (store, report) = StateStore::open_with_report(&db_path).unwrap();
    assert!(!report.migrated);
    assert_eq!(report.original_version, CURRENT_STATE_DB_SCHEMA_VERSION);
    assert_eq!(report.target_version, CURRENT_STATE_DB_SCHEMA_VERSION);
    assert_eq!(report.backup_path, None);
    assert!(!backup_path_for_version(&db_path, 0).exists());
    assert_eq!(
        store.schema_version().unwrap(),
        CURRENT_STATE_DB_SCHEMA_VERSION
    );
    assert_eq!(store.applied_migrations().unwrap().len(), 1);
}

#[test]
fn future_schema_versions_are_rejected_without_modifying_files_or_creating_backups() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ConfigManager::open(dir.path()).unwrap();

    // Future settings.toml
    let future_settings = format!(
        "schema_version = {}\nproxy_mode = \"rule\"\nfuture_flag = true\n",
        CURRENT_SYNCABLE_SCHEMA_VERSION + 2
    );
    std::fs::write(manager.settings_path(), &future_settings).unwrap();

    let err = manager.load_syncable_with_report().unwrap_err();
    assert!(matches!(
        err,
        ConfigError::UnsupportedSchemaVersion {
            domain: SchemaDomain::Syncable,
            found,
            max_supported: CURRENT_SYNCABLE_SCHEMA_VERSION,
        } if found == CURRENT_SYNCABLE_SCHEMA_VERSION + 2
    ));
    assert_eq!(
        std::fs::read_to_string(manager.settings_path()).unwrap(),
        future_settings
    );
    assert!(
        !backup_path_for_version(
            &manager.settings_path(),
            CURRENT_SYNCABLE_SCHEMA_VERSION + 2
        )
        .exists()
    );

    // Future local.toml
    let future_local = format!(
        "schema_version = {}\nfuture_local_field = \"keep-me\"\n",
        CURRENT_LOCAL_SCHEMA_VERSION + 3
    );
    std::fs::write(manager.local_path(), &future_local).unwrap();

    let err_local = manager.load_local_with_report().unwrap_err();
    assert!(matches!(
        err_local,
        ConfigError::UnsupportedSchemaVersion {
            domain: SchemaDomain::Local,
            found,
            max_supported: CURRENT_LOCAL_SCHEMA_VERSION,
        } if found == CURRENT_LOCAL_SCHEMA_VERSION + 3
    ));
    assert_eq!(
        std::fs::read_to_string(manager.local_path()).unwrap(),
        future_local
    );
    assert!(
        !backup_path_for_version(&manager.local_path(), CURRENT_LOCAL_SCHEMA_VERSION + 3).exists()
    );

    // Future state.db (user_version = CURRENT + 4)
    let db_path = manager.state_db_path();
    let future_db_ver = CURRENT_STATE_DB_SCHEMA_VERSION + 4;
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE future_table (id INTEGER PRIMARY KEY);
             PRAGMA user_version = {future_db_ver};"
        ))
        .unwrap();
    }
    let before_bytes = std::fs::read(&db_path).unwrap();

    let err_db = manager.open_state_store_with_report().unwrap_err();
    assert!(matches!(
        err_db,
        ConfigError::UnsupportedSchemaVersion {
            domain: SchemaDomain::StateDb,
            found,
            max_supported: CURRENT_STATE_DB_SCHEMA_VERSION,
        } if found == future_db_ver
    ));
    assert_eq!(std::fs::read(&db_path).unwrap(), before_bytes);
    assert!(!backup_path_for_version(&db_path, future_db_ver).exists());
}
