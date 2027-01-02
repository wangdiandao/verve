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

/// Supported canonical terminal shell identifiers persisted in `local.toml` (`terminal_shell`).
pub const VALID_TERMINAL_SHELLS: [&str; 6] =
    ["powershell", "bash", "zsh", "fish", "nushell", "cmd"];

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

/// Validates and canonicalizes a machine-local terminal proxy shell identifier (`"powershell"`
/// [or `"pwsh"`], `"bash"`, `"zsh"`, `"fish"`, `"nushell"`, or `"cmd"`, case-insensitive).
pub fn normalize_terminal_shell(raw: &str) -> Result<String, ConfigError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed == "pwsh" {
        return Ok("powershell".to_owned());
    }
    if VALID_TERMINAL_SHELLS.contains(&trimmed.as_str()) {
        Ok(trimmed)
    } else {
        Err(ConfigError::InvalidField {
            field: "terminal_shell",
            value: raw.to_owned(),
            reason: "expected one of \"powershell\", \"bash\", \"zsh\", \"fish\", \"nushell\", or \"cmd\""
                .into(),
        })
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

/// A validated, machine-local external PAC location.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct PacUrl(String);

impl PacUrl {
    /// Absolute HTTP(S) URL handed directly to Windows.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for PacUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PacUrl([redacted])")
    }
}

impl TryFrom<String> for PacUrl {
    type Error = &'static str;
    fn try_from(raw: String) -> Result<Self, Self::Error> {
        const INVALID: &str = "invalid external PAC URL";
        let text = raw.trim();
        let url = url::Url::parse(text).map_err(|_| INVALID)?;
        let (_, authority) = text.split_once("://").ok_or(INVALID)?;
        let host = authority.split(['/', '?', '#']).next().unwrap_or_default();
        if host.is_empty()
            || host.contains('@')
            || !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || url.port() == Some(0)
            || url.fragment().is_some()
            || text.contains(['\\', '"'])
            || text.chars().any(|c| c.is_control() || c.is_whitespace())
            || url.as_str().len() > 2048
        {
            return Err(INVALID);
        }
        Ok(Self(url.into()))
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
    /// External Windows PAC location. Absence selects fixed proxy takeover.
    pub system_proxy_pac_url: Option<PacUrl>,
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
    /// Request high contrast even when the system uses normal contrast.
    pub high_contrast: bool,
    /// Optional preferred shell for copying terminal proxy environment commands (`"powershell"`,
    /// `"bash"`, `"zsh"`, `"fish"`, `"nushell"`, or `"cmd"`). `None` uses the platform default.
    pub terminal_shell: Option<String>,
}

impl Default for LocalMachineConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_LOCAL_SCHEMA_VERSION,
            mihomo_binary_path: None,
            system_proxy_pac_url: None,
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
            high_contrast: false,
            terminal_shell: None,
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
        #[cfg(windows)]
        dpapi::unprotect_webdav_secrets(&mut config.webdav);
        config.normalize_and_validate()?;
        Ok((config, report))
    }

    /// Validates and serializes this configuration into a TOML string.
    ///
    /// On Windows, non-empty `webdav.password` and `webdav.backup_passphrase` values are
    /// transparently protected with per-user DPAPI (`CryptProtectData` with
    /// `CRYPTPROTECT_UI_FORBIDDEN`) and stored with a `"dpapi:"` prefix.
    pub fn to_toml_string(&self) -> Result<String, ConfigError> {
        let mut normalized = self.clone();
        normalized.normalize_and_validate()?;
        #[cfg(windows)]
        dpapi::protect_webdav_secrets(&mut normalized.webdav)?;
        Ok(toml::to_string_pretty(&normalized)?)
    }

    /// Returns a diagnostic-safe copy with all machine-local secrets and WebDAV credentials
    /// replaced by [`REDACTED_PLACEHOLDER`].
    pub fn sanitized(&self) -> Self {
        let mut copy = self.clone();
        copy.system_proxy_pac_url = None;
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
        if let Some(shell) = &self.terminal_shell {
            let trimmed = shell.trim();
            if trimmed.is_empty() {
                self.terminal_shell = None;
            } else {
                self.terminal_shell = Some(normalize_terminal_shell(trimmed)?);
            }
        }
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

/// Opaque, user-bound local backup credential. Only the protected value is serializable.
#[derive(Clone, Serialize, Deserialize)]
pub struct LocalBackupCredential(String);

impl LocalBackupCredential {
    fn unavailable() -> ConfigError {
        ConfigError::InvalidField {
            field: "local_backup.passphrase",
            value: "[REDACTED]".into(),
            reason: "local backup credential unavailable".into(),
        }
    }
    /// Protect a new passphrase for this Windows user.
    pub fn protect(passphrase: &str) -> Result<Self, ConfigError> {
        if passphrase.is_empty() || passphrase.len() > 512 {
            return Err(Self::unavailable());
        }
        #[cfg(windows)]
        {
            dpapi::protect_secret(
                "local_backup.passphrase",
                &format!("local-backup-v1:{passphrase}"),
            )
            .map(Self)
        }
        #[cfg(not(windows))]
        Err(Self::unavailable())
    }

    /// Open this credential only for the duration of an archive operation.
    pub fn resolve(&self) -> Result<String, ConfigError> {
        #[cfg(windows)]
        if self.0.starts_with("dpapi:") {
            let mut value = self.0.clone();
            dpapi::unprotect_secret_in_place(&mut value);
            if let Some(passphrase) = value
                .strip_prefix("local-backup-v1:")
                .filter(|s| !s.is_empty())
            {
                return Ok(passphrase.to_owned());
            }
        }
        Err(Self::unavailable())
    }
}

#[cfg(windows)]
mod dpapi {
    use std::ffi::c_void;
    use std::ptr;

    use super::WebDavConfig;
    use crate::ConfigError;

    const DPAPI_PREFIX: &str = "dpapi:";
    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[repr(C)]
    struct CryptIntegerBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            p_data_in: *const CryptIntegerBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const CryptIntegerBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut CryptIntegerBlob,
        ) -> i32;

        fn CryptUnprotectData(
            p_data_in: *const CryptIntegerBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const CryptIntegerBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut CryptIntegerBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    }

    pub(super) fn protect_webdav_secrets(webdav: &mut WebDavConfig) -> Result<(), ConfigError> {
        webdav.password = protect_secret("webdav.password", &webdav.password)?;
        webdav.backup_passphrase =
            protect_secret("webdav.backup_passphrase", &webdav.backup_passphrase)?;
        Ok(())
    }

    pub(super) fn unprotect_webdav_secrets(webdav: &mut WebDavConfig) {
        unprotect_secret_in_place(&mut webdav.password);
        unprotect_secret_in_place(&mut webdav.backup_passphrase);
    }

    pub(super) fn protect_secret(field: &'static str, raw: &str) -> Result<String, ConfigError> {
        if raw.is_empty() || raw.starts_with(DPAPI_PREFIX) {
            return Ok(raw.to_owned());
        }
        let plain = raw.as_bytes();
        let cb_data = u32::try_from(plain.len()).map_err(|_| ConfigError::InvalidField {
            field,
            value: "[REDACTED]".into(),
            reason: "secret exceeds DPAPI buffer length".into(),
        })?;
        let input = CryptIntegerBlob {
            cb_data,
            pb_data: plain.as_ptr().cast_mut(),
        };
        let mut output = CryptIntegerBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        // SAFETY: `input` points to valid bytes for the duration of the call; `output` is
        // populated by Windows and released via `LocalFree` before returning.
        let ok = unsafe {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 || output.pb_data.is_null() {
            return Err(ConfigError::InvalidField {
                field,
                value: "[REDACTED]".into(),
                reason: format!(
                    "Windows DPAPI CryptProtectData failed: {}",
                    std::io::Error::last_os_error()
                ),
            });
        }
        // SAFETY: `output.pb_data` is non-null with `output.cb_data` initialized bytes allocated
        // by DPAPI. Copy into a Rust `Vec<u8>` and immediately release with `LocalFree`.
        let cipher = unsafe {
            let slice = std::slice::from_raw_parts(output.pb_data, output.cb_data as usize);
            let copied = slice.to_vec();
            LocalFree(output.pb_data.cast());
            copied
        };
        Ok(format!("{DPAPI_PREFIX}{}", encode_base64(&cipher)))
    }

    pub(super) fn unprotect_secret_in_place(value: &mut String) {
        let Some(encoded) = value.strip_prefix(DPAPI_PREFIX) else {
            // Legacy plaintext entry: preserve seamlessly without modification.
            return;
        };
        let Some(cipher) = decode_base64(encoded.trim()) else {
            value.clear();
            return;
        };
        let Ok(cb_data) = u32::try_from(cipher.len()) else {
            value.clear();
            return;
        };
        let input = CryptIntegerBlob {
            cb_data,
            pb_data: cipher.as_ptr().cast_mut(),
        };
        let mut output = CryptIntegerBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        // SAFETY: `input` points to `cipher` for the duration of the call; `output` is allocated
        // by Windows and freed via `LocalFree`.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 || output.pb_data.is_null() {
            // Decryption fails when a portable config moves across Windows user/machine profiles;
            // clear the unusable secret so the rest of `local.toml` still loads intact.
            value.clear();
            return;
        }
        // SAFETY: `output.pb_data` is non-null with `output.cb_data` bytes; copy and free.
        let plain = unsafe {
            let slice = std::slice::from_raw_parts(output.pb_data, output.cb_data as usize);
            let copied = slice.to_vec();
            LocalFree(output.pb_data.cast());
            copied
        };
        match String::from_utf8(plain) {
            Ok(decoded) => *value = decoded,
            Err(_) => value.clear(),
        }
    }

    const B64_TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    fn encode_base64(input: &[u8]) -> String {
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        let mut i = 0;
        while i < input.len() {
            let b0 = input[i];
            let b1 = if i + 1 < input.len() { input[i + 1] } else { 0 };
            let b2 = if i + 2 < input.len() { input[i + 2] } else { 0 };
            let triple = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
            out.push(B64_TABLE[((triple >> 18) & 0x3F) as usize] as char);
            out.push(B64_TABLE[((triple >> 12) & 0x3F) as usize] as char);
            if i + 1 < input.len() {
                out.push(B64_TABLE[((triple >> 6) & 0x3F) as usize] as char);
            } else {
                out.push('=');
            }
            if i + 2 < input.len() {
                out.push(B64_TABLE[(triple & 0x3F) as usize] as char);
            } else {
                out.push('=');
            }
            i += 3;
        }
        out
    }

    fn decode_base64(input: &str) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(input.len() * 3 / 4);
        let mut accum: u32 = 0;
        let mut bits: u8 = 0;
        for byte in input.bytes() {
            if byte.is_ascii_whitespace() || byte == b'=' {
                continue;
            }
            let val = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' | b'-' => 62,
                b'/' | b'_' => 63,
                _ => return None,
            };
            accum = (accum << 6) | u32::from(val);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push(((accum >> bits) & 0xFF) as u8);
            }
        }
        Some(out)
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

    #[cfg(windows)]
    #[test]
    fn windows_dpapi_protects_webdav_secrets_and_reads_legacy_plaintext() {
        let local = LocalMachineConfig {
            webdav: WebDavConfig {
                enabled: true,
                url: "https://dav.example.com/remote.php/dav".into(),
                username: "alice".into(),
                password: "super-secret-password".into(),
                remote_dir: "/verve-backups".into(),
                backup_passphrase: "vault-master-passphrase".into(),
                auto_sync_interval_mins: Some(30),
                use_proxy: true,
            },
            ..Default::default()
        };

        let serialized = local.to_toml_string().expect("serialize with DPAPI");
        assert!(!serialized.contains("super-secret-password"));
        assert!(!serialized.contains("vault-master-passphrase"));
        assert!(serialized.contains("password = \"dpapi:"));
        assert!(serialized.contains("backup_passphrase = \"dpapi:"));

        let restored = LocalMachineConfig::from_toml_str(&serialized).expect("decrypt DPAPI");
        assert_eq!(restored.webdav.password, "super-secret-password");
        assert_eq!(restored.webdav.backup_passphrase, "vault-master-passphrase");
        assert!(restored.webdav.use_proxy);

        // Legacy plaintext `local.toml` continues to load seamlessly.
        let legacy_toml = r#"
schema_version = 1

[webdav]
enabled = true
url = "https://dav.example.com"
username = "bob"
password = "legacy-plain-password"
backup_passphrase = "legacy-plain-passphrase"
"#;
        let legacy = LocalMachineConfig::from_toml_str(legacy_toml).expect("legacy plaintext");
        assert_eq!(legacy.webdav.password, "legacy-plain-password");
        assert_eq!(legacy.webdav.backup_passphrase, "legacy-plain-passphrase");

        // Corrupt DPAPI payload clears only the unusable secret without failing config load.
        let corrupt_toml = r#"
schema_version = 1

[webdav]
enabled = false
url = "https://dav.example.com"
username = "carol"
password = "dpapi:!!!not-valid-dpapi!!!"
backup_passphrase = "dpapi:AAAA"
"#;
        let recovered = LocalMachineConfig::from_toml_str(corrupt_toml).expect("corrupt dpapi");
        assert_eq!(recovered.webdav.username, "carol");
        assert!(recovered.webdav.password.is_empty());
        assert!(recovered.webdav.backup_passphrase.is_empty());

        // Sanitized diagnostic TOML uses REDACTED_PLACEHOLDER, never DPAPI ciphertext.
        let sanitized = local.to_sanitized_toml_string().expect("sanitized toml");
        assert!(sanitized.contains(REDACTED_PLACEHOLDER));
        assert!(!sanitized.contains("dpapi:"));
        assert!(!sanitized.contains("super-secret-password"));
        assert!(!sanitized.contains("vault-master-passphrase"));
    }
}

#[cfg(test)]
mod pac_tests {
    use super::*;
    #[test]
    fn pac_addresses_are_validated_local_and_redacted() {
        for raw in [
            "",
            "file:///C:/test",
            "data:text/plain,foo",
            "https:///test",
            "http://user:pw@host/script",
            "http://host/a b",
            "https://host/#bad",
            "https://host:0",
            "http://host/\nabc",
        ] {
            assert!(PacUrl::try_from(raw.to_owned()).is_err(), "{raw}");
        }
        let url =
            PacUrl::try_from(" https://Example.com/secret.pac?token=abc ".to_owned()).unwrap();
        assert_eq!(url.as_str(), "https://example.com/secret.pac?token=abc");
        let local = LocalMachineConfig {
            system_proxy_pac_url: Some(url),
            ..Default::default()
        };
        assert_eq!(
            LocalMachineConfig::from_toml_str(&local.to_toml_string().unwrap()).unwrap(),
            local
        );
        assert!(!format!("{local:?}").contains("secret.pac"));
        assert!(
            !local
                .to_sanitized_toml_string()
                .unwrap()
                .contains("secret.pac")
        );
        assert!(
            LocalMachineConfig::from_toml_str("")
                .unwrap()
                .system_proxy_pac_url
                .is_none()
        );
    }
}
