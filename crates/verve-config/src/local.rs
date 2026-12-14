use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ConfigError;
use crate::sanitize::{REDACTED_PLACEHOLDER, sanitize_url_credentials_and_query};
use crate::schema::{
    CURRENT_LOCAL_SCHEMA_VERSION, MigrationReport, SchemaDomain, parse_and_migrate_toml,
};
use crate::syncable::validate_tun_interface_name;

/// Default remote collection directory used by WebDAV sync.
pub const DEFAULT_WEBDAV_REMOTE_DIR: &str = "/verve-backups";

/// Default machine-local Material 3 UI density (`"standard"`).
pub const DEFAULT_UI_DENSITY: &str = "standard";

/// Validates and canonicalizes a machine-local UI density string (`"compact"`, `"standard"`, or
/// `"comfortable"`, case-insensitive).
pub fn normalize_ui_density(raw: &str) -> Result<String, ConfigError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "compact" | "standard" | "comfortable" => Ok(trimmed),
        _ => Err(ConfigError::InvalidField {
            field: "ui_density",
            value: raw.to_owned(),
            reason: "expected one of \"compact\", \"standard\", or \"comfortable\"".into(),
        }),
    }
}

/// Machine-local WebDAV backup synchronization settings stored in `local.toml`.
///
/// Kept strictly in the machine-local domain so server credentials and backup
/// encryption passphrases are never leaked into exported syncable archives.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Whether WebDAV requests should route through the local Verve proxy.
    pub use_proxy: bool,
}

impl fmt::Debug for WebDavConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_url = sanitize_url_credentials_and_query(&self.url);
        let redacted_password = if self.password.is_empty() {
            ""
        } else {
            "[REDACTED]"
        };
        let redacted_passphrase = if self.backup_passphrase.is_empty() {
            ""
        } else {
            "[REDACTED]"
        };
        f.debug_struct("WebDavConfig")
            .field("enabled", &self.enabled)
            .field("url", &redacted_url)
            .field("username", &self.username)
            .field("password", &redacted_password)
            .field("remote_dir", &self.remote_dir)
            .field("backup_passphrase", &redacted_passphrase)
            .field("auto_sync_interval_mins", &self.auto_sync_interval_mins)
            .field("use_proxy", &self.use_proxy)
            .finish()
    }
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
            use_proxy: false,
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

    /// Returns a diagnostic-safe copy with WebDAV URL, username, password, and backup
    /// passphrase redacted whenever non-empty.
    pub fn sanitized(&self) -> Self {
        let mut copy = self.clone();
        if !copy.url.is_empty() {
            copy.url = REDACTED_PLACEHOLDER.to_owned();
        }
        if !copy.username.is_empty() {
            copy.username = REDACTED_PLACEHOLDER.to_owned();
        }
        if !copy.password.is_empty() {
            copy.password = REDACTED_PLACEHOLDER.to_owned();
        }
        if !copy.backup_passphrase.is_empty() {
            copy.backup_passphrase = REDACTED_PLACEHOLDER.to_owned();
        }
        copy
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
    /// Whether Verve should automatically check GitHub Releases for updates on startup.
    pub auto_check_updates: bool,
    /// Optional semantic version (without leading `v`) skipped by the user for automatic update prompts.
    pub skipped_update_version: Option<String>,
    /// Machine-local WebDAV backup synchronization settings.
    pub webdav: WebDavConfig,
    /// Remembered main window width in logical pixels.
    pub window_width: Option<u32>,
    /// Remembered main window height in logical pixels.
    pub window_height: Option<u32>,
    /// Machine-local Material 3 UI density (`"compact"`, `"standard"`, or `"comfortable"`).
    pub ui_density: String,
}

impl Default for LocalMachineConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_LOCAL_SCHEMA_VERSION,
            mihomo_binary_path: None,
            service_mode_enabled: false,
            tun_interface_name: None,
            auto_launch: false,
            silent_start: false,
            auto_check_updates: true,
            skipped_update_version: None,
            webdav: WebDavConfig::default(),
            window_width: None,
            window_height: None,
            ui_density: DEFAULT_UI_DENSITY.into(),
        }
    }
}

impl LocalMachineConfig {
    /// Parses `local.toml`, migrating older schema versions forward if necessary.
    pub fn from_toml_str(raw: &str) -> Result<Self, ConfigError> {
        let (config, _report) = Self::from_toml_str_with_report(raw)?;
        Ok(config)
    }

    /// Parses `local.toml`, migrating older schema versions forward step-by-step and
    /// returning both the validated configuration and its [`MigrationReport`].
    pub fn from_toml_str_with_report(raw: &str) -> Result<(Self, MigrationReport), ConfigError> {
        let (mut config, report): (Self, MigrationReport) = parse_and_migrate_toml(
            SchemaDomain::Local,
            raw,
            CURRENT_LOCAL_SCHEMA_VERSION,
            migrate_local_step,
        )?;
        config.normalize_and_validate()?;
        Ok((config, report))
    }

    /// Validates and serializes this configuration into a TOML string.
    pub fn to_toml_string(&self) -> Result<String, ConfigError> {
        let mut normalized = self.clone();
        normalized.normalize_and_validate()?;
        Ok(toml::to_string_pretty(&normalized)?)
    }

    /// Returns a diagnostic-safe copy with all machine-local secrets and WebDAV credentials
    /// replaced by [`REDACTED_PLACEHOLDER`].
    pub fn sanitized(&self) -> Self {
        let mut copy = self.clone();
        copy.webdav = self.webdav.sanitized();
        copy
    }

    /// Serializes a redacted diagnostic TOML representation of this configuration without
    /// leaking WebDAV URLs, usernames, passwords, or backup passphrases.
    pub fn to_sanitized_toml_string(&self) -> Result<String, ConfigError> {
        let sanitized = self.sanitized();
        Ok(toml::to_string_pretty(&sanitized)?)
    }

    /// Normalizes canonical fields and validates invariants.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        self.schema_version = CURRENT_LOCAL_SCHEMA_VERSION;
        if let Some(name) = &self.tun_interface_name {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                self.tun_interface_name = None;
            } else {
                validate_tun_interface_name(trimmed)?;
                if trimmed != name {
                    self.tun_interface_name = Some(trimmed.to_owned());
                }
            }
        }
        if let Some(ver) = &self.skipped_update_version {
            let trimmed = ver
                .trim()
                .strip_prefix('v')
                .or_else(|| ver.trim().strip_prefix('V'))
                .unwrap_or(ver.trim());
            if trimmed.is_empty() {
                self.skipped_update_version = None;
            } else if trimmed != ver {
                self.skipped_update_version = Some(trimmed.to_owned());
            }
        }
        self.ui_density = normalize_ui_density(&self.ui_density)?;
        self.webdav.normalize_and_validate()?;
        Ok(())
    }
}

fn migrate_local_step(from_version: u32, _table: &mut toml::Table) -> Result<(), ConfigError> {
    match from_version {
        0 => {
            // v0 -> v1: missing fields fall back to LocalMachineConfig::default() during
            // deserialization, and `schema_version` is upgraded deterministically to 1.
            Ok(())
        }
        other => Err(ConfigError::UnsupportedSchemaVersion {
            domain: SchemaDomain::Local,
            found: other,
            max_supported: CURRENT_LOCAL_SCHEMA_VERSION,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webdav_config_debug_redacts_secrets_and_url_credentials() {
        let cfg = WebDavConfig {
            enabled: true,
            url: "https://davuser:urlpass@dav.example.com/remote.php/dav?token=qsecret".into(),
            username: "alice".into(),
            password: "super-secret-password".into(),
            remote_dir: "/verve-backups".into(),
            backup_passphrase: "vault-master-passphrase".into(),
            auto_sync_interval_mins: Some(30),
            use_proxy: false,
        };
        let rendered = format!("{cfg:?}");
        for forbidden in [
            "urlpass",
            "qsecret",
            "super-secret-password",
            "vault-master-passphrase",
        ] {
            assert!(
                !rendered.contains(forbidden),
                "WebDavConfig Debug leaked `{forbidden}`: {rendered}"
            );
        }
        assert!(rendered.contains("[REDACTED]"));
        assert!(rendered.contains("dav.example.com/remote.php/dav"));

        let local = LocalMachineConfig {
            webdav: cfg,
            ..Default::default()
        };
        let local_rendered = format!("{local:?}");
        assert!(!local_rendered.contains("super-secret-password"));
        assert!(!local_rendered.contains("vault-master-passphrase"));
    }
}
