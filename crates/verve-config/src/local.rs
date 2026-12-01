use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ConfigError;
use crate::schema::{CURRENT_SCHEMA_VERSION, parse_and_migrate_toml};

/// Default remote collection directory used by WebDAV sync.
pub const DEFAULT_WEBDAV_REMOTE_DIR: &str = "/verve-backups";

/// Machine-local WebDAV backup synchronization settings stored in `local.toml`.
///
/// Kept strictly in the machine-local domain so server credentials and backup
/// encryption passphrases are never leaked into exported syncable archives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebDavConfig {
    /// Whether scheduled WebDAV automatic backup sync is enabled.
    pub enabled: bool,
    /// Base WebDAV server URL (`http://` or `https://`).
    pub url: String,
    /// HTTP Basic Auth username.
    pub username: String,
    /// HTTP Basic Auth password or app token.
    pub password: String,
    /// Remote directory path storing encrypted Verve snapshots.
    pub remote_dir: String,
    /// Encryption passphrase used for automatic and one-click WebDAV backups.
    pub backup_passphrase: String,
    /// Optional automatic backup interval in minutes (`None` or `Some(0)` disables).
    pub auto_sync_interval_mins: Option<u32>,
}

impl Default for WebDavConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: String::new(),
            username: String::new(),
            password: String::new(),
            remote_dir: DEFAULT_WEBDAV_REMOTE_DIR.into(),
            backup_passphrase: String::new(),
            auto_sync_interval_mins: None,
        }
    }
}

impl WebDavConfig {
    /// Normalizes fields and validates WebDAV invariants when enabled or URL is set.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        self.url = self.url.trim().trim_end_matches('/').to_owned();
        self.username = self.username.trim().to_owned();
        let remote = self.remote_dir.trim();
        if remote.is_empty() {
            self.remote_dir = DEFAULT_WEBDAV_REMOTE_DIR.to_owned();
        } else {
            if remote.split(['/', '\\']).any(|seg| seg == "..") {
                return Err(ConfigError::InvalidField {
                    field: "webdav.remote_dir",
                    value: self.remote_dir.clone(),
                    reason: "remote_dir must not contain `..`".into(),
                });
            }
            self.remote_dir = remote.to_owned();
        }

        if let Some(0) = self.auto_sync_interval_mins {
            self.auto_sync_interval_mins = None;
        }

        if !self.url.is_empty()
            && !(self.url.starts_with("http://") || self.url.starts_with("https://"))
        {
            return Err(ConfigError::InvalidField {
                field: "webdav.url",
                value: self.url.clone(),
                reason: "WebDAV URL must start with http:// or https://".into(),
            });
        }

        if self.enabled && self.url.is_empty() {
            return Err(ConfigError::InvalidField {
                field: "webdav.url",
                value: String::new(),
                reason: "WebDAV URL must not be empty when WebDAV sync is enabled".into(),
            });
        }

        Ok(())
    }
}

/// Machine-local configuration domain persisted to `local.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalMachineConfig {
    /// Configuration schema version for deterministic forward migrations.
    pub schema_version: u32,
    /// Optional explicit path override to the Mihomo kernel executable.
    pub mihomo_binary_path: Option<PathBuf>,
    /// Whether privileged `verve-service` supervision is enabled.
    pub service_mode_enabled: bool,
    /// Optional custom TUN network interface name.
    pub tun_interface_name: Option<String>,
    /// Whether Verve should launch automatically on user login.
    pub auto_launch: bool,
    /// Whether Verve should start silently in the system tray without opening the main window.
    pub silent_start: bool,
    /// Machine-local WebDAV backup synchronization settings.
    pub webdav: WebDavConfig,
    /// Remembered main window width in logical pixels.
    pub window_width: Option<u32>,
    /// Remembered main window height in logical pixels.
    pub window_height: Option<u32>,
}

impl Default for LocalMachineConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            mihomo_binary_path: None,
            service_mode_enabled: false,
            tun_interface_name: None,
            auto_launch: false,
            silent_start: false,
            webdav: WebDavConfig::default(),
            window_width: None,
            window_height: None,
        }
    }
}

impl LocalMachineConfig {
    /// Parses `local.toml`, migrating older schema versions forward if necessary.
    pub fn from_toml_str(raw: &str) -> Result<Self, ConfigError> {
        let mut config: Self = parse_and_migrate_toml(raw, migrate_local_v0)?;
        config.normalize_and_validate()?;
        Ok(config)
    }

    /// Validates and serializes this configuration into a TOML string.
    pub fn to_toml_string(&self) -> Result<String, ConfigError> {
        let mut normalized = self.clone();
        normalized.normalize_and_validate()?;
        Ok(toml::to_string_pretty(&normalized)?)
    }

    /// Normalizes canonical fields and validates invariants.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        self.schema_version = CURRENT_SCHEMA_VERSION;
        if let Some(name) = &self.tun_interface_name {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                self.tun_interface_name = None;
            } else if trimmed != name {
                self.tun_interface_name = Some(trimmed.to_owned());
            }
        }
        self.webdav.normalize_and_validate()?;
        Ok(())
    }
}

fn migrate_local_v0(_table: &mut toml::Table) -> Result<(), ConfigError> {
    // v0 -> v1: missing fields fall back to LocalMachineConfig::default() during deserialization,
    // and `schema_version` is upgraded deterministically to CURRENT_SCHEMA_VERSION.
    Ok(())
}
