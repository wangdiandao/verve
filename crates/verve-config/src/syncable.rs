use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

use crate::ConfigError;
use crate::sanitize::{
    REDACTED_PLACEHOLDER, sanitize_url_credentials_and_query, sanitize_yaml_secrets,
};
use crate::schema::{
    CURRENT_SYNCABLE_SCHEMA_VERSION, MigrationReport, SchemaDomain, parse_and_migrate_toml,
    validate_safe_file_name,
};

/// Origin metadata for an imported or local proxy profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProfileSource {
    /// Profile authored or imported locally from a file.
    Local,
    /// Remote subscription URL with optional periodic refresh interval and HTTP options.
    Remote {
        /// Subscription source URL.
        url: String,
        /// Automatic update interval in minutes, if enabled.
        #[serde(default)]
        update_interval_mins: Option<u32>,
        /// Whether subscription requests should route through the local Verve proxy.
        #[serde(default)]
        use_proxy: bool,
        /// Optional custom HTTP `User-Agent` header for subscription fetches.
        #[serde(default)]
        user_agent: Option<String>,
        /// Optional custom HTTP timeout in seconds (`1..=300`) for subscription fetches.
        #[serde(default)]
        timeout_secs: Option<u64>,
    },
}

/// Registered profile entry stored in [`SyncableConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileEntry {
    /// Stable unique profile identifier.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Local or remote origin details.
    pub source: ProfileSource,
    /// Relative YAML file name inside `profiles/`.
    pub file_name: String,
    /// Optional per-profile declarative Merge YAML file name inside `overrides/`.
    #[serde(default)]
    pub merge_file_name: Option<String>,
    /// Optional per-profile JS script file name inside `overrides/`.
    #[serde(default)]
    pub script_file_name: Option<String>,
}

/// Default probe URL used for proxy latency measurements.
pub const DEFAULT_DELAY_TEST_URL: &str = "http://www.gstatic.com/generate_204";

/// Default timeout in milliseconds used for proxy latency probes.
pub const DEFAULT_DELAY_TEST_TIMEOUT_MS: u64 = 5_000;

/// Minimum permitted delay test timeout in milliseconds.
pub const MIN_DELAY_TEST_TIMEOUT_MS: u64 = 500;

/// Maximum permitted delay test timeout in milliseconds.
pub const MAX_DELAY_TEST_TIMEOUT_MS: u64 = 30_000;

/// Default number of days to retain rotated application log files (`0` disables cleanup).
pub const DEFAULT_LOG_RETENTION_DAYS: u32 = 7;

/// Maximum permitted log retention period in days.
pub const MAX_LOG_RETENTION_DAYS: u32 = 365;

/// Default Fake-IP CIDR range injected by curated DNS override mode.
pub const DEFAULT_FAKE_IP_RANGE: &str = "198.18.0.1/16";

/// Default TCP socket address for the opt-in Mihomo external controller.
pub const DEFAULT_EXTERNAL_CONTROLLER_ADDR: &str = "127.0.0.1:9090";

/// Minimum required character length for [`ExternalControllerConfig::secret`] when enabled.
pub const MIN_EXTERNAL_CONTROLLER_SECRET_LEN: usize = 8;

/// Default curated DNS override YAML template used when switching to raw YAML mode.
pub const DEFAULT_DNS_RAW_YAML: &str = "\
enable: true
enhanced-mode: fake-ip
fake-ip-range: 198.18.0.1/16
default-nameserver:
  - 223.5.5.5
  - 119.29.29.29
nameserver:
  - https://doh.pub/dns-query
  - https://dns.alidns.com/dns-query
fallback:
  - https://1.1.1.1/dns-query
  - https://dns.google/dns-query
";

/// Minimum permitted IPv6/TUN interface MTU.
const MIN_TUN_MTU: u16 = 1280;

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

/// Global desktop shortcut bindings persisted in `settings.toml`.
///
/// All action bindings default to `None` and `enabled` defaults to `false` so a fresh
/// installation registers zero global hotkeys and never conflicts with OS or user shortcuts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeysConfig {
    /// Whether global OS hotkeys are active.
    pub enabled: bool,
    /// Shortcut to show or hide the main Verve window (for example `"Ctrl+Alt+V"`).
    pub toggle_window: Option<String>,
    /// Shortcut to toggle OS system proxy on or off.
    pub toggle_system_proxy: Option<String>,
    /// Shortcut to toggle TUN virtual interface capture on or off.
    pub toggle_tun: Option<String>,
    /// Shortcut to cycle proxy routing mode (`rule -> global -> direct -> rule`).
    pub cycle_proxy_mode: Option<String>,
    /// Shortcut to restart the managed Mihomo kernel.
    pub restart_kernel: Option<String>,
}

impl HotkeysConfig {
    /// Returns all currently assigned `(action_key, canonical_shortcut)` pairs in stable order.
    pub fn bindings(&self) -> Vec<(&'static str, &str)> {
        let mut out = Vec::new();
        for (name, binding) in [
            ("toggle_window", self.toggle_window.as_deref()),
            ("toggle_system_proxy", self.toggle_system_proxy.as_deref()),
            ("toggle_tun", self.toggle_tun.as_deref()),
            ("cycle_proxy_mode", self.cycle_proxy_mode.as_deref()),
            ("restart_kernel", self.restart_kernel.as_deref()),
        ] {
            if let Some(shortcut) = binding {
                out.push((name, shortcut));
            }
        }
        out
    }

    /// Normalizes all configured shortcuts to canonical form (`Win+Ctrl+Alt+Shift+<Key>`),
    /// clears blank bindings to `None`, validates syntax, and rejects duplicate bindings
    /// across distinct actions.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        let mut seen: BTreeMap<String, &'static str> = BTreeMap::new();
        for (field, slot) in [
            ("hotkeys.toggle_window", &mut self.toggle_window),
            ("hotkeys.toggle_system_proxy", &mut self.toggle_system_proxy),
            ("hotkeys.toggle_tun", &mut self.toggle_tun),
            ("hotkeys.cycle_proxy_mode", &mut self.cycle_proxy_mode),
            ("hotkeys.restart_kernel", &mut self.restart_kernel),
        ] {
            if let Some(raw) = slot.take() {
                if raw.trim().is_empty() {
                    continue;
                }
                let canonical = normalize_hotkey_shortcut_for_field(field, &raw)?;
                if let Some(existing) = seen.insert(canonical.clone(), field) {
                    return Err(ConfigError::InvalidField {
                        field,
                        value: canonical,
                        reason: format!(
                            "duplicate hotkey binding already assigned to `{existing}`"
                        ),
                    });
                }
                *slot = Some(canonical);
            }
        }
        Ok(())
    }
}

/// Validates and normalizes a global hotkey shortcut string into canonical form
/// (`Win+Ctrl+Alt+Shift+<Key>`, for example `"Ctrl+Alt+V"` or `"Win+Alt+T"`).
///
/// Rules (aligned 1:1 with `verve-sys::HotkeySpec`):
/// - Requires at least one modifier (`Win`, `Ctrl`, `Alt`, or `Shift`).
/// - Rejects duplicate modifiers, empty segments, and missing or multiple primary keys.
/// - Accepts `A`–`Z`, `0`–`9`, `F1`–`F12`, navigation keys (`Space`, `Tab`, `Enter`,
///   `Backspace`, `Insert`, `Delete`, `Home`, `End`, `PageUp`, `PageDown`, `Up`, `Down`,
///   `Left`, `Right`), and OEM punctuation keys (`Minus`, `Equal`, `BracketLeft`,
///   `BracketRight`, `Backslash`, `Semicolon`, `Quote`, `Comma`, `Period`, `Slash`,
///   `Backquote`). `Escape` is intentionally disallowed because Windows reserves
///   `Ctrl+Esc` / `Alt+Esc`.
pub fn normalize_hotkey_shortcut(raw: &str) -> Result<String, ConfigError> {
    normalize_hotkey_shortcut_for_field("hotkeys", raw)
}

fn normalize_hotkey_shortcut_for_field(
    field: &'static str,
    raw: &str,
) -> Result<String, ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::InvalidField {
            field,
            value: raw.to_owned(),
            reason: "hotkey shortcut must not be empty".into(),
        });
    }

    let mut has_ctrl = false;
    let mut has_alt = false;
    let mut has_shift = false;
    let mut has_win = false;
    let mut primary_key: Option<String> = None;

    for segment in trimmed.split('+') {
        let token = segment.trim();
        if token.is_empty() {
            return Err(ConfigError::InvalidField {
                field,
                value: raw.to_owned(),
                reason: "hotkey shortcut contains an empty '+' segment".into(),
            });
        }

        let lower = token.to_ascii_lowercase();
        match lower.as_str() {
            "ctrl" | "control" => {
                if has_ctrl {
                    return Err(ConfigError::InvalidField {
                        field,
                        value: raw.to_owned(),
                        reason: "duplicate modifier `Ctrl`".into(),
                    });
                }
                has_ctrl = true;
            }
            "alt" | "opt" | "option" => {
                if has_alt {
                    return Err(ConfigError::InvalidField {
                        field,
                        value: raw.to_owned(),
                        reason: "duplicate modifier `Alt`".into(),
                    });
                }
                has_alt = true;
            }
            "shift" => {
                if has_shift {
                    return Err(ConfigError::InvalidField {
                        field,
                        value: raw.to_owned(),
                        reason: "duplicate modifier `Shift`".into(),
                    });
                }
                has_shift = true;
            }
            "win" | "super" | "meta" | "cmd" | "command" => {
                if has_win {
                    return Err(ConfigError::InvalidField {
                        field,
                        value: raw.to_owned(),
                        reason: "duplicate modifier `Win`".into(),
                    });
                }
                has_win = true;
            }
            _ => {
                if primary_key.is_some() {
                    return Err(ConfigError::InvalidField {
                        field,
                        value: raw.to_owned(),
                        reason: "hotkey shortcut must contain exactly one primary key".into(),
                    });
                }
                let canonical_key =
                    normalize_primary_key(token).ok_or_else(|| ConfigError::InvalidField {
                        field,
                        value: raw.to_owned(),
                        reason: format!("unsupported hotkey key `{token}`"),
                    })?;
                primary_key = Some(canonical_key);
            }
        }
    }

    if !(has_ctrl || has_alt || has_shift || has_win) {
        return Err(ConfigError::InvalidField {
            field,
            value: raw.to_owned(),
            reason: "hotkey shortcut must include at least one modifier (Ctrl, Alt, Shift, or Win)"
                .into(),
        });
    }

    let key = primary_key.ok_or_else(|| ConfigError::InvalidField {
        field,
        value: raw.to_owned(),
        reason: "hotkey shortcut must include a primary key after modifiers".into(),
    })?;

    let mut parts = Vec::with_capacity(5);
    if has_win {
        parts.push("Win".to_owned());
    }
    if has_ctrl {
        parts.push("Ctrl".to_owned());
    }
    if has_alt {
        parts.push("Alt".to_owned());
    }
    if has_shift {
        parts.push("Shift".to_owned());
    }
    parts.push(key);
    Ok(parts.join("+"))
}

fn normalize_primary_key(token: &str) -> Option<String> {
    if token.len() == 1 {
        let ch = token.chars().next()?;
        if ch.is_ascii_alphabetic() {
            return Some(ch.to_ascii_uppercase().to_string());
        }
        if ch.is_ascii_digit() {
            return Some(ch.to_string());
        }
    }

    let lower = token.to_ascii_lowercase();
    if let Some(num_str) = lower.strip_prefix('f') {
        if !num_str.is_empty()
            && !num_str.starts_with('0')
            && num_str.bytes().all(|b| b.is_ascii_digit())
            && let Ok(num) = num_str.parse::<u8>()
            && (1..=12).contains(&num)
        {
            return Some(format!("F{num}"));
        }
        return None;
    }

    let named = match lower.as_str() {
        "space" | "spacebar" => "Space",
        "tab" => "Tab",
        "enter" | "return" => "Enter",
        "backspace" | "bs" => "Backspace",
        "insert" | "ins" => "Insert",
        "delete" | "del" => "Delete",
        "home" => "Home",
        "end" => "End",
        "pageup" | "pgup" => "PageUp",
        "pagedown" | "pgdn" | "pgdown" => "PageDown",
        "up" | "arrowup" => "Up",
        "down" | "arrowdown" => "Down",
        "left" | "arrowleft" => "Left",
        "right" | "arrowright" => "Right",
        "-" | "minus" | "hyphen" => "Minus",
        "=" | "equal" | "equals" => "Equal",
        "[" | "bracketleft" | "lbracket" => "BracketLeft",
        "]" | "bracketright" | "rbracket" => "BracketRight",
        "\\" | "backslash" => "Backslash",
        ";" | "semicolon" => "Semicolon",
        "'" | "quote" | "apostrophe" => "Quote",
        "," | "comma" => "Comma",
        "." | "period" | "dot" => "Period",
        "/" | "slash" => "Slash",
        "`" | "backquote" | "grave" | "tilde" => "Backquote",
        _ => return None,
    };
    Some(named.to_owned())
}

/// Opt-in Mihomo external TCP controller settings persisted in `settings.toml`.
///
/// By default Verve controls Mihomo strictly over a local Named Pipe / UDS control
/// socket and leaves TCP external control disabled (`enabled = false`). When enabled,
/// a non-empty strong `secret` (at least [`MIN_EXTERNAL_CONTROLLER_SECRET_LEN`] characters)
/// and valid `host:port` socket address are enforced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// DNS override configuration persisted in `settings.toml`.
///
/// Supports both a curated form mode (`mode = "form"`) and a raw YAML mode (`mode = "yaml"`)
/// injected by `verve-compiler` when `enabled` is `true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DnsConfig {
    /// Whether Verve injects a custom DNS override into compiled profiles.
    pub enabled: bool,
    /// Editor/injection mode: `"form"` (curated fields) or `"yaml"` (raw YAML mapping).
    pub mode: String,
    /// Mihomo DNS enhanced mode (`"fake-ip"` or `"redir-host"`).
    pub enhanced_mode: String,
    /// CIDR pool used for Fake-IP allocation (for example `"198.18.0.1/16"`).
    pub fake_ip_range: String,
    /// Domain patterns bypassing Fake-IP allocation.
    pub fake_ip_filter: Vec<String>,
    /// Bootstrap DNS servers used to resolve DoH/DoT nameserver hostnames.
    pub default_nameserver: Vec<String>,
    /// Primary DNS nameservers.
    pub nameserver: Vec<String>,
    /// Direct DNS nameservers used for direct outbound traffic (`direct-nameserver`).
    pub direct_nameserver: Vec<String>,
    /// Fallback DNS nameservers.
    pub fallback: Vec<String>,
    /// Static hostname-to-IP overrides injected into Mihomo `hosts`.
    pub hosts: BTreeMap<String, String>,
    /// Raw Mihomo `dns` YAML document used when `mode == "yaml"`.
    pub raw_yaml: String,
}

impl Default for DnsConfig {
    fn default() -> Self {
        Self::safe_defaults()
    }
}

impl DnsConfig {
    /// Returns curated safe default DNS settings (disabled by default until opted in).
    pub fn safe_defaults() -> Self {
        Self {
            enabled: false,
            mode: "form".into(),
            enhanced_mode: "fake-ip".into(),
            fake_ip_range: DEFAULT_FAKE_IP_RANGE.into(),
            fake_ip_filter: vec![
                "*.lan".into(),
                "*.local".into(),
                "localhost.ptlogin2.qq.com".into(),
            ],
            default_nameserver: vec!["223.5.5.5".into(), "119.29.29.29".into()],
            nameserver: vec![
                "https://doh.pub/dns-query".into(),
                "https://dns.alidns.com/dns-query".into(),
            ],
            direct_nameserver: Vec::new(),
            fallback: vec![
                "https://1.1.1.1/dns-query".into(),
                "https://dns.google/dns-query".into(),
            ],
            hosts: BTreeMap::new(),
            raw_yaml: DEFAULT_DNS_RAW_YAML.into(),
        }
    }

    /// Normalizes string/list fields and validates DNS configuration invariants.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        let mode = self.mode.trim().to_ascii_lowercase();
        match mode.as_str() {
            "form" | "yaml" => self.mode = mode,
            _ => {
                return Err(ConfigError::InvalidField {
                    field: "dns.mode",
                    value: self.mode.clone(),
                    reason: "expected \"form\" or \"yaml\"".into(),
                });
            }
        }

        let enhanced = self.enhanced_mode.trim().to_ascii_lowercase();
        match enhanced.as_str() {
            "fake-ip" | "redir-host" => self.enhanced_mode = enhanced,
            _ => {
                return Err(ConfigError::InvalidField {
                    field: "dns.enhanced_mode",
                    value: self.enhanced_mode.clone(),
                    reason: "expected \"fake-ip\" or \"redir-host\"".into(),
                });
            }
        }

        let fake_ip_range = self.fake_ip_range.trim().to_owned();
        self.fake_ip_range = if fake_ip_range.is_empty() {
            DEFAULT_FAKE_IP_RANGE.to_owned()
        } else {
            fake_ip_range
        };

        self.fake_ip_filter = clean_string_list(&self.fake_ip_filter);
        self.default_nameserver = clean_string_list(&self.default_nameserver);
        self.nameserver = clean_string_list(&self.nameserver);
        self.direct_nameserver = clean_string_list(&self.direct_nameserver);
        self.fallback = clean_string_list(&self.fallback);

        let mut cleaned_hosts = BTreeMap::new();
        for (host, value) in &self.hosts {
            let k = host.trim();
            let v = value.trim();
            if !k.is_empty() && !v.is_empty() {
                cleaned_hosts.insert(k.to_owned(), v.to_owned());
            }
        }
        self.hosts = cleaned_hosts;

        if self.enabled && self.mode == "yaml" && self.raw_yaml.trim().is_empty() {
            return Err(ConfigError::InvalidField {
                field: "dns.raw_yaml",
                value: String::new(),
                reason: "DNS raw YAML must not be empty when YAML mode is enabled".into(),
            });
        }

        Ok(())
    }

    /// Returns a diagnostic-safe copy with credentials/tokens scrubbed from DNS URLs and `raw_yaml`.
    pub fn sanitized(&self) -> Self {
        let mut copy = self.clone();
        copy.default_nameserver = copy
            .default_nameserver
            .iter()
            .map(|entry| sanitize_url_credentials_and_query(entry))
            .collect();
        copy.nameserver = copy
            .nameserver
            .iter()
            .map(|entry| sanitize_url_credentials_and_query(entry))
            .collect();
        copy.direct_nameserver = copy
            .direct_nameserver
            .iter()
            .map(|entry| sanitize_url_credentials_and_query(entry))
            .collect();
        copy.fallback = copy
            .fallback
            .iter()
            .map(|entry| sanitize_url_credentials_and_query(entry))
            .collect();
        copy.raw_yaml = sanitize_yaml_secrets(&copy.raw_yaml);
        copy
    }
}

fn clean_string_list(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|entry| entry.trim().to_owned())
        .filter(|entry| !entry.is_empty())
        .collect()
}

/// TUN virtual interface configuration persisted in `settings.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TunConfig {
    /// Network stack (`"system"`, `"gvisor"`, or `"mixed"`).
    pub stack: String,
    /// Whether the kernel should automatically configure OS routing tables.
    pub auto_route: bool,
    /// Whether strict route enforcement is enabled.
    pub strict_route: bool,
    /// DNS hijack rules (for example `["any:53"]`).
    pub dns_hijack: Vec<String>,
    /// Virtual interface MTU (validated `>= 1280`).
    pub mtu: u16,
    /// CIDR address ranges excluded from TUN routing.
    pub route_exclude_address: Vec<String>,
}

impl Default for TunConfig {
    fn default() -> Self {
        Self {
            stack: "mixed".into(),
            auto_route: true,
            strict_route: true,
            dns_hijack: vec!["any:53".to_owned()],
            mtu: 9000,
            route_exclude_address: Vec::new(),
        }
    }
}

impl TunConfig {
    /// Returns the safe default TUN configuration (`stack = "mixed"`, `mtu = 9000`).
    pub fn safe_defaults() -> Self {
        Self::default()
    }

    /// Normalizes string/list fields and validates TUN invariants.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        let normalized_stack = self.stack.trim().to_ascii_lowercase();
        match normalized_stack.as_str() {
            "system" | "gvisor" | "mixed" => {
                self.stack = normalized_stack;
            }
            _ => {
                return Err(ConfigError::InvalidField {
                    field: "tun.stack",
                    value: self.stack.clone(),
                    reason: "expected one of \"system\", \"gvisor\", or \"mixed\"".into(),
                });
            }
        }

        if self.mtu < MIN_TUN_MTU {
            return Err(ConfigError::InvalidField {
                field: "tun.mtu",
                value: self.mtu.to_string(),
                reason: format!("MTU must be at least {MIN_TUN_MTU}"),
            });
        }

        self.dns_hijack = self
            .dns_hijack
            .iter()
            .map(|entry| entry.trim().to_owned())
            .filter(|entry| !entry.is_empty())
            .collect();

        self.route_exclude_address = self
            .route_exclude_address
            .iter()
            .map(|entry| entry.trim().to_owned())
            .filter(|entry| !entry.is_empty())
            .collect();

        Ok(())
    }
}

/// Syncable configuration domain persisted to `settings.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncableConfig {
    /// Configuration schema version for deterministic forward migrations.
    pub schema_version: u32,
    /// Active routing mode (`"rule"`, `"global"`, or `"direct"`).
    pub proxy_mode: String,
    /// Combined HTTP/SOCKS5 listening port (`mixed-port`).
    pub mixed_port: u16,
    /// Whether inbound proxy connections from LAN hosts are accepted.
    pub allow_lan: bool,
    /// Whether IPv6 resolution and forwarding are enabled.
    pub ipv6: bool,
    /// Kernel log severity (`"debug"`, `"info"`, `"warning"`, or `"error"`).
    pub log_level: String,
    /// Whether OS system proxy settings should be managed by Verve.
    pub system_proxy_enabled: bool,
    /// Host/CIDR patterns bypassed by the OS system proxy.
    pub system_proxy_bypass: Vec<String>,
    /// Whether TUN virtual interface traffic capture is enabled.
    pub tun_enabled: bool,
    /// Detailed TUN interface configuration injected when `tun_enabled` is `true`.
    pub tun: TunConfig,
    /// Identifier of the currently selected active profile, if any.
    pub active_profile_id: Option<String>,
    /// Registered user profiles (stored in display order).
    pub profiles: Vec<ProfileEntry>,
    /// Whether global declarative Merge (`overrides/global.merge.yaml`) is enabled.
    pub global_merge_enabled: bool,
    /// Whether global JS override script (`overrides/global.script.js`) is enabled.
    pub global_script_enabled: bool,
    /// Declarative quick rules prepended ahead of profile rules.
    pub quick_rules: Vec<String>,
    /// UI color theme preference (`"system"`, `"light"`, or `"dark"`).
    pub theme_mode: String,
    /// Optional Material 3 dynamic-color seed color encoded as ARGB (`0xFFRRGGBB`).
    pub theme_seed_color: Option<u32>,
    /// Preferred UI locale tag (for example `"zh-CN"` or `"en-US"`).
    pub locale: String,
    /// Default HTTP URL used for proxy latency probes.
    pub default_delay_test_url: String,
    /// Default timeout in milliseconds used for proxy latency probes (`500..=30000`).
    pub default_delay_test_timeout_ms: u64,
    /// Whether Mihomo unified delay measurement (`unified-delay`) is enabled.
    pub unified_delay: bool,
    /// Whether active connections are automatically closed when switching proxy nodes.
    pub auto_close_connections: bool,
    /// DNS override configuration (curated form or raw YAML dual-mode).
    pub dns: DnsConfig,
    /// Number of days to retain rotated application log files (`0` disables auto-cleanup).
    pub log_retention_days: u32,
    /// Optional global desktop hotkey bindings (all unbound and disabled by default).
    pub hotkeys: HotkeysConfig,
    /// Opt-in Mihomo external TCP controller configuration (disabled by default).
    pub external_controller: ExternalControllerConfig,
    /// Whether exiting from the system tray or menu prompts for confirmation.
    pub confirm_on_exit: bool,
}

impl Default for SyncableConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SYNCABLE_SCHEMA_VERSION,
            proxy_mode: "rule".into(),
            mixed_port: 7897,
            allow_lan: false,
            ipv6: false,
            log_level: "info".into(),
            system_proxy_enabled: false,
            system_proxy_bypass: Vec::new(),
            tun_enabled: false,
            tun: TunConfig::default(),
            active_profile_id: None,
            profiles: Vec::new(),
            global_merge_enabled: false,
            global_script_enabled: false,
            quick_rules: Vec::new(),
            theme_mode: "system".into(),
            theme_seed_color: None,
            locale: "zh-CN".into(),
            default_delay_test_url: DEFAULT_DELAY_TEST_URL.into(),
            default_delay_test_timeout_ms: DEFAULT_DELAY_TEST_TIMEOUT_MS,
            unified_delay: false,
            auto_close_connections: false,
            dns: DnsConfig::default(),
            log_retention_days: DEFAULT_LOG_RETENTION_DAYS,
            hotkeys: HotkeysConfig::default(),
            external_controller: ExternalControllerConfig::default(),
            confirm_on_exit: false,
        }
    }
}

impl SyncableConfig {
    /// Parses `settings.toml`, migrating older schema versions forward if necessary.
    pub fn from_toml_str(raw: &str) -> Result<Self, ConfigError> {
        let (config, _report) = Self::from_toml_str_with_report(raw)?;
        Ok(config)
    }

    /// Parses `settings.toml`, migrating older schema versions forward step-by-step and
    /// returning both the validated configuration and its [`MigrationReport`].
    pub fn from_toml_str_with_report(raw: &str) -> Result<(Self, MigrationReport), ConfigError> {
        let (mut config, report): (Self, MigrationReport) = parse_and_migrate_toml(
            SchemaDomain::Syncable,
            raw,
            CURRENT_SYNCABLE_SCHEMA_VERSION,
            migrate_syncable_step,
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

    /// Reorders `self.profiles` in place to match `ordered_ids`.
    ///
    /// `ordered_ids` must be an exact permutation of existing profile identifiers (no duplicates,
    /// no unknown identifiers, and no missing identifiers).
    pub fn reorder_profiles(&mut self, ordered_ids: &[String]) -> Result<(), ConfigError> {
        let mut seen = HashSet::with_capacity(ordered_ids.len());
        for id in ordered_ids {
            if !seen.insert(id.as_str()) {
                return Err(ConfigError::InvalidField {
                    field: "ordered_ids",
                    value: id.clone(),
                    reason: "ordered_ids contains duplicate profile identifiers".into(),
                });
            }
        }

        let existing: HashSet<&str> = self.profiles.iter().map(|p| p.id.as_str()).collect();
        for id in ordered_ids {
            if !existing.contains(id.as_str()) {
                return Err(ConfigError::InvalidField {
                    field: "ordered_ids",
                    value: id.clone(),
                    reason: "ordered_ids references an unknown profile identifier".into(),
                });
            }
        }

        if ordered_ids.len() != self.profiles.len() {
            return Err(ConfigError::InvalidField {
                field: "ordered_ids",
                value: format!("{} of {} profiles", ordered_ids.len(), self.profiles.len()),
                reason: "ordered_ids must include every existing profile identifier exactly once"
                    .into(),
            });
        }

        let mut by_id: HashMap<String, ProfileEntry> = self
            .profiles
            .drain(..)
            .map(|entry| (entry.id.clone(), entry))
            .collect();
        for id in ordered_ids {
            if let Some(entry) = by_id.remove(id) {
                self.profiles.push(entry);
            }
        }
        Ok(())
    }

    /// Returns a diagnostic-safe copy of this configuration with secrets, tokens, and
    /// subscription URLs replaced by [`REDACTED_PLACEHOLDER`].
    pub fn sanitized(&self) -> Self {
        let mut copy = self.clone();
        copy.external_controller = self.external_controller.sanitized();
        copy.dns = self.dns.sanitized();
        copy.default_delay_test_url =
            sanitize_url_credentials_and_query(&self.default_delay_test_url);
        for profile in &mut copy.profiles {
            if let ProfileSource::Remote { url, .. } = &mut profile.source
                && !url.is_empty()
            {
                *url = REDACTED_PLACEHOLDER.to_owned();
            }
        }
        copy
    }

    /// Serializes a redacted diagnostic TOML representation of this configuration without
    /// leaking controller secrets, subscription URLs, or DNS credentials.
    pub fn to_sanitized_toml_string(&self) -> Result<String, ConfigError> {
        let sanitized = self.sanitized();
        Ok(toml::to_string_pretty(&sanitized)?)
    }

    /// Normalizes canonical string fields and validates invariants.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        self.schema_version = CURRENT_SYNCABLE_SCHEMA_VERSION;
        self.proxy_mode = normalize_proxy_mode(&self.proxy_mode)?;
        if self.mixed_port == 0 {
            return Err(ConfigError::InvalidField {
                field: "mixed_port",
                value: "0".into(),
                reason: "mixed_port must be greater than 0".into(),
            });
        }
        self.log_level = normalize_log_level(&self.log_level)?;
        self.tun.normalize_and_validate()?;
        self.theme_mode = normalize_theme_mode(&self.theme_mode)?;
        self.locale = normalize_locale(&self.locale)?;
        let delay_url = self.default_delay_test_url.trim().to_owned();
        if delay_url.is_empty() {
            return Err(ConfigError::InvalidField {
                field: "default_delay_test_url",
                value: self.default_delay_test_url.clone(),
                reason: "default_delay_test_url must not be empty".into(),
            });
        }
        self.default_delay_test_url = delay_url;
        if !(MIN_DELAY_TEST_TIMEOUT_MS..=MAX_DELAY_TEST_TIMEOUT_MS)
            .contains(&self.default_delay_test_timeout_ms)
        {
            return Err(ConfigError::InvalidField {
                field: "default_delay_test_timeout_ms",
                value: self.default_delay_test_timeout_ms.to_string(),
                reason: format!(
                    "timeout must be between {MIN_DELAY_TEST_TIMEOUT_MS} and {MAX_DELAY_TEST_TIMEOUT_MS} ms"
                ),
            });
        }
        self.dns.normalize_and_validate()?;
        if self.log_retention_days > MAX_LOG_RETENTION_DAYS {
            return Err(ConfigError::InvalidField {
                field: "log_retention_days",
                value: self.log_retention_days.to_string(),
                reason: format!("log_retention_days must be at most {MAX_LOG_RETENTION_DAYS}"),
            });
        }
        self.hotkeys.normalize_and_validate()?;
        self.external_controller.normalize_and_validate()?;

        for profile in &mut self.profiles {
            if profile.id.trim().is_empty() {
                return Err(ConfigError::InvalidField {
                    field: "profiles.id",
                    value: profile.id.clone(),
                    reason: "profile id must not be empty".into(),
                });
            }
            if profile.name.trim().is_empty() {
                return Err(ConfigError::InvalidField {
                    field: "profiles.name",
                    value: profile.name.clone(),
                    reason: "profile name must not be empty".into(),
                });
            }
            validate_safe_file_name("profiles.file_name", &profile.file_name)?;
            if let Some(merge_file) = &profile.merge_file_name {
                validate_safe_file_name("profiles.merge_file_name", merge_file)?;
            }
            if let Some(script_file) = &profile.script_file_name {
                validate_safe_file_name("profiles.script_file_name", script_file)?;
            }
            if let ProfileSource::Remote {
                url,
                user_agent,
                timeout_secs,
                ..
            } = &mut profile.source
            {
                if url.trim().is_empty() {
                    return Err(ConfigError::InvalidField {
                        field: "profiles.source.url",
                        value: url.clone(),
                        reason: "remote profile URL must not be empty".into(),
                    });
                }
                if let Some(ua) = user_agent.take() {
                    let trimmed = ua.trim();
                    if !trimmed.is_empty() {
                        *user_agent = Some(trimmed.to_owned());
                    }
                }
                if let Some(timeout) = *timeout_secs
                    && !(1..=300).contains(&timeout)
                {
                    return Err(ConfigError::InvalidField {
                        field: "profiles.source.timeout_secs",
                        value: timeout.to_string(),
                        reason: "timeout_secs must be between 1 and 300 seconds".into(),
                    });
                }
            }
        }

        Ok(())
    }
}

fn migrate_syncable_step(from_version: u32, _table: &mut toml::Table) -> Result<(), ConfigError> {
    match from_version {
        0 => {
            // v0 -> v1: missing fields fall back to SyncableConfig::default() during
            // deserialization, and `schema_version` is upgraded deterministically to 1.
            Ok(())
        }
        other => Err(ConfigError::UnsupportedSchemaVersion {
            domain: SchemaDomain::Syncable,
            found: other,
            max_supported: CURRENT_SYNCABLE_SCHEMA_VERSION,
        }),
    }
}

fn normalize_proxy_mode(raw: &str) -> Result<String, ConfigError> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "rule" | "global" | "direct" => Ok(normalized),
        _ => Err(ConfigError::InvalidField {
            field: "proxy_mode",
            value: raw.to_owned(),
            reason: "expected one of \"rule\", \"global\", or \"direct\"".into(),
        }),
    }
}

fn normalize_log_level(raw: &str) -> Result<String, ConfigError> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "debug" | "info" | "warning" | "error" => Ok(normalized),
        "warn" => Ok("warning".into()),
        _ => Err(ConfigError::InvalidField {
            field: "log_level",
            value: raw.to_owned(),
            reason: "expected one of \"debug\", \"info\", \"warning\", or \"error\"".into(),
        }),
    }
}

fn normalize_theme_mode(raw: &str) -> Result<String, ConfigError> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "system" | "light" | "dark" => Ok(normalized),
        _ => Err(ConfigError::InvalidField {
            field: "theme_mode",
            value: raw.to_owned(),
            reason: "expected one of \"system\", \"light\", or \"dark\"".into(),
        }),
    }
}

/// Normalizes and validates a UI locale tag (`"zh-CN"` or `"en-US"`).
pub fn normalize_locale(raw: &str) -> Result<String, ConfigError> {
    let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
    match normalized.as_str() {
        "zh" | "zh-cn" => Ok("zh-CN".to_owned()),
        "en" | "en-us" => Ok("en-US".to_owned()),
        _ => Err(ConfigError::InvalidField {
            field: "locale",
            value: raw.to_owned(),
            reason: "expected \"zh-CN\" or \"en-US\"".into(),
        }),
    }
}
