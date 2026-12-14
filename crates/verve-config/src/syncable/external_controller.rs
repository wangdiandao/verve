use std::collections::HashSet;
use std::fmt;
use std::net::SocketAddr;

use rand::RngExt;
use serde::{Deserialize, Serialize};

use crate::ConfigError;
use crate::sanitize::REDACTED_PLACEHOLDER;

use super::clean_string_list;

/// Default TCP socket address for the opt-in Mihomo external controller.
pub const DEFAULT_EXTERNAL_CONTROLLER_ADDR: &str = "127.0.0.1:9090";

/// Minimum required character length for [`ExternalControllerConfig::secret`] when enabled.
pub const MIN_EXTERNAL_CONTROLLER_SECRET_LEN: usize = 8;

/// Length of freshly generated CSPRNG controller secrets (190+ bits of entropy).
pub const GENERATED_CONTROLLER_SECRET_LEN: usize = 32;

const CONTROLLER_SECRET_ALPHABET: &[u8] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// Trivially weak placeholder secrets rejected when the external TCP controller is enabled.
const WEAK_CONTROLLER_SECRETS: &[&str] = &[
    "12345678",
    "123456789",
    "1234567890",
    "password",
    "changeme",
    "qwertyui",
    "admin123",
];

/// Generates a cryptographically strong, unbiased alphanumeric Bearer secret
/// (`GENERATED_CONTROLLER_SECRET_LEN` = 32 characters) using the OS CSPRNG via `rand::rng()`.
pub fn generate_controller_secret() -> String {
    let mut rng = rand::rng();
    let mut secret = String::with_capacity(GENERATED_CONTROLLER_SECRET_LEN);
    for _ in 0..GENERATED_CONTROLLER_SECRET_LEN {
        let idx = rng.random_range(0..CONTROLLER_SECRET_ALPHABET.len());
        secret.push(CONTROLLER_SECRET_ALPHABET[idx] as char);
    }
    secret
}

/// Opt-in Mihomo external TCP controller settings persisted in `settings.toml`.
///
/// By default Verve controls Mihomo strictly over a local Named Pipe / UDS control
/// socket and leaves TCP external control disabled (`enabled = false`). When enabled,
/// a non-empty strong `secret` (at least [`MIN_EXTERNAL_CONTROLLER_SECRET_LEN`] characters)
/// and valid `host:port` socket address are enforced.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalControllerConfig {
    /// Whether Mihomo exposes an external HTTP/WebSocket TCP controller.
    pub enabled: bool,
    /// Socket address (`IP:port`, for example `"127.0.0.1:9090"` or `"[::1]:9090"`).
    pub listen_addr: String,
    /// Shared bearer secret required on TCP controller requests when `enabled` is `true`.
    pub secret: String,
    /// Allowed CORS origins (`"*"` or `http(s)://...`) injected into `external-controller-cors`.
    pub cors_allow_origins: Vec<String>,
    /// Whether `external-controller-cors.allow-private-network` is enabled.
    pub cors_allow_private_network: bool,
}

impl fmt::Debug for ExternalControllerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_secret = if self.secret.is_empty() {
            ""
        } else {
            "[REDACTED]"
        };
        f.debug_struct("ExternalControllerConfig")
            .field("enabled", &self.enabled)
            .field("listen_addr", &self.listen_addr)
            .field("secret", &redacted_secret)
            .field("cors_allow_origins", &self.cors_allow_origins)
            .field(
                "cors_allow_private_network",
                &self.cors_allow_private_network,
            )
            .finish()
    }
}

impl Default for ExternalControllerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            listen_addr: DEFAULT_EXTERNAL_CONTROLLER_ADDR.into(),
            secret: String::new(),
            cors_allow_origins: Vec::new(),
            cors_allow_private_network: false,
        }
    }
}

impl ExternalControllerConfig {
    /// Normalizes fields and validates socket address, CORS origins, and secret strength.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        let trimmed_addr = self.listen_addr.trim();
        let effective_addr = if trimmed_addr.is_empty() {
            DEFAULT_EXTERNAL_CONTROLLER_ADDR
        } else {
            trimmed_addr
        };
        let parsed: SocketAddr = effective_addr
            .parse()
            .map_err(|_| ConfigError::InvalidField {
                field: "external_controller.listen_addr",
                value: self.listen_addr.clone(),
                reason: "expected a valid IP:port socket address (for example 127.0.0.1:9090)"
                    .into(),
            })?;
        if parsed.port() == 0 {
            return Err(ConfigError::InvalidField {
                field: "external_controller.listen_addr",
                value: self.listen_addr.clone(),
                reason: "external controller port must be greater than 0".into(),
            });
        }
        self.listen_addr = parsed.to_string();

        if self.secret.chars().any(|ch| ch.is_control()) {
            return Err(ConfigError::InvalidField {
                field: "external_controller.secret",
                value: format!("<redacted len={}>", self.secret.chars().count()),
                reason: "secret must not contain control characters".into(),
            });
        }

        if self.enabled {
            validate_controller_secret(&self.secret)?;
        }

        let cleaned_origins = clean_string_list(&self.cors_allow_origins);
        for origin in &cleaned_origins {
            if !is_valid_cors_origin(origin) {
                return Err(ConfigError::InvalidField {
                    field: "external_controller.cors_allow_origins",
                    value: origin.clone(),
                    reason: "CORS origin must be `*` or start with `http://` or `https://`".into(),
                });
            }
        }
        self.cors_allow_origins = cleaned_origins;

        Ok(())
    }

    /// Returns a diagnostic-safe copy with any non-empty `secret` replaced by [`REDACTED_PLACEHOLDER`].
    pub fn sanitized(&self) -> Self {
        let mut copy = self.clone();
        if !copy.secret.is_empty() {
            copy.secret = REDACTED_PLACEHOLDER.to_owned();
        }
        copy
    }
}

fn validate_controller_secret(secret: &str) -> Result<(), ConfigError> {
    let char_count = secret.chars().count();
    let redacted_len = format!("<redacted len={char_count}>");

    if secret.trim().is_empty() {
        return Err(ConfigError::InvalidField {
            field: "external_controller.secret",
            value: redacted_len,
            reason: "secret must not be empty when external controller is enabled".into(),
        });
    }
    if secret.trim() != secret {
        return Err(ConfigError::InvalidField {
            field: "external_controller.secret",
            value: redacted_len,
            reason: "secret must not have leading or trailing whitespace".into(),
        });
    }
    if char_count < MIN_EXTERNAL_CONTROLLER_SECRET_LEN {
        return Err(ConfigError::InvalidField {
            field: "external_controller.secret",
            value: redacted_len,
            reason: format!(
                "secret must be at least {MIN_EXTERNAL_CONTROLLER_SECRET_LEN} characters when external controller is enabled"
            ),
        });
    }
    let unique_chars: HashSet<char> = secret.chars().collect();
    if unique_chars.len() < 2 {
        return Err(ConfigError::InvalidField {
            field: "external_controller.secret",
            value: redacted_len,
            reason: "secret is too weak (must contain at least 2 distinct characters)".into(),
        });
    }
    let lower = secret.to_ascii_lowercase();
    if WEAK_CONTROLLER_SECRETS.contains(&lower.as_str()) {
        return Err(ConfigError::InvalidField {
            field: "external_controller.secret",
            value: redacted_len,
            reason: "secret is too weak (common placeholder value rejected)".into(),
        });
    }
    Ok(())
}

fn is_valid_cors_origin(origin: &str) -> bool {
    if origin == "*" {
        return true;
    }
    if origin.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    if let Some(rest) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    {
        return !rest.is_empty();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_controller_config_debug_redacts_secret() {
        let cfg = ExternalControllerConfig {
            enabled: true,
            listen_addr: "127.0.0.1:9090".into(),
            secret: "TopSecretBearerToken12345".into(),
            cors_allow_origins: vec!["https://yacd.example.com".into()],
            cors_allow_private_network: false,
        };
        let rendered = format!("{cfg:?}");
        assert!(
            !rendered.contains("TopSecretBearerToken12345"),
            "ExternalControllerConfig Debug leaked secret: {rendered}"
        );
        assert!(rendered.contains("[REDACTED]"));
        assert!(rendered.contains("127.0.0.1:9090"));

        let empty = ExternalControllerConfig::default();
        let empty_rendered = format!("{empty:?}");
        assert!(!empty_rendered.contains("[REDACTED]"));
    }
}
