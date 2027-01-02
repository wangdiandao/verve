//! Dual-domain configuration schema, forward migrations, SQLite metadata, and atomic persistence.

mod atomic;
pub mod chains;
pub mod composition;
mod error;
mod local;
mod manager;
mod quarantine;
mod recovery;
pub mod rule_library;
pub mod rule_preview;
mod sanitize;
mod schema;
mod state;
mod syncable;
mod usage;
pub mod visual;

pub use atomic::{atomic_write_bytes, atomic_write_str};
pub use error::ConfigError;
pub use local::{
    DEFAULT_UI_DENSITY, DEFAULT_WEBDAV_REMOTE_DIR, LocalBackupCredential, LocalMachineConfig,
    PacUrl, VALID_TERMINAL_SHELLS, WebDavConfig, normalize_terminal_shell, normalize_ui_density,
};
pub use manager::{
    APP_ID, APP_NAME, APP_ORG, APP_QUALIFIER, ConfigManager, DEV_APP_ID, DEV_APP_NAME,
    PORTABLE_DATA_DIR, PORTABLE_MARKER_FILE, instance_app_id, is_dev_build, is_portable_install,
    portable_data_dir, portable_data_dir_for_exe,
};
pub use recovery::{SaveOutcome, StoreNotice, StoreNoticeKind, rolling_backup_path};
pub use sanitize::{
    REDACTED_PLACEHOLDER, sanitize_url_credentials_and_query, sanitize_yaml_secrets,
};
pub use schema::{
    CURRENT_LOCAL_SCHEMA_VERSION, CURRENT_SCHEMA_VERSION, CURRENT_STATE_DB_SCHEMA_VERSION,
    CURRENT_SYNCABLE_SCHEMA_VERSION, MigrationReport, SchemaDomain, backup_path_for_version,
};
pub use state::history::{SubscriptionHistory, SubscriptionRevision};
pub use state::{
    KV_META_GEO_LAST_CHECKED, KV_META_GEO_LAST_RESULT, KV_META_INBOUND_PREFIX,
    KV_META_SERVICE_RECEIPT_KEY, KV_META_SUB_HTTP_PREFIX, KV_META_WEBDAV_FINGERPRINT,
    KV_META_WEBDAV_LAST_SYNC, MAX_KV_META_VALUE_BYTES, ProfileUsage, StateDbMigrationRecord,
    StateStore,
};
pub use syncable::{
    ALLOWED_GEO_AUTO_UPDATE_INTERVAL_DAYS, DEFAULT_DELAY_TEST_TIMEOUT_MS, DEFAULT_DELAY_TEST_URL,
    DEFAULT_DNS_RAW_YAML, DEFAULT_EXTERNAL_CONTROLLER_ADDR, DEFAULT_FAKE_IP_FILTERS,
    DEFAULT_FAKE_IP_RANGE, DEFAULT_FAKE_IP_RANGE6, DEFAULT_FIND_PROCESS_MODE,
    DEFAULT_GEO_AUTO_UPDATE_INTERVAL_DAYS, DEFAULT_LOG_RETENTION_DAYS,
    DEFAULT_PROXY_SERVER_NAMESERVERS, DEFAULT_SNIFFER_SKIP_DOMAINS,
    DEFAULT_SYSPROXY_GUARD_INTERVAL_SECS, DEFAULT_TUN_DNS_HIJACK, DEFAULT_TUN_MTU, DnsConfig,
    ExternalControllerConfig, GENERATED_CONTROLLER_SECRET_LEN, HotkeysConfig,
    MAX_DELAY_TEST_TIMEOUT_MS, MAX_LOG_RETENTION_DAYS, MAX_SUBSCRIPTION_TIMEOUT_SECS,
    MAX_SYSPROXY_GUARD_INTERVAL_SECS, MIN_DELAY_TEST_TIMEOUT_MS,
    MIN_EXTERNAL_CONTROLLER_SECRET_LEN, MIN_SUBSCRIPTION_TIMEOUT_SECS,
    MIN_SYSPROXY_GUARD_INTERVAL_SECS, MIN_TUN_MTU, ProfileEntry, ProfileSource, QuickRule,
    SnifferMode, SyncableConfig, TunConfig, generate_controller_secret,
    normalize_find_process_mode, normalize_geo_auto_update_interval_days,
    normalize_hotkey_shortcut, normalize_locale, validate_tun_interface_name,
};
pub use usage::{
    UsageBatch, UsageBucket, UsageDetail, UsageDetailBucket, UsageDimension, UsagePeriod,
    UsageStore, UsageToken, UsageWrite,
};
