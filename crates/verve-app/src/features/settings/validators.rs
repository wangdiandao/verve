//! Pure validation, formatting, and projection helpers for the Settings feature slice.

use std::collections::BTreeMap;

use gpui::{App, Entity, Focusable, Window};
use gpui_material::{NumberInputState, TextAreaState, TextFieldState};
use gpui_material_symbols::Symbol;
use verve_core::SettingsSlice;
use verve_core::config::{
    MAX_DELAY_TEST_TIMEOUT_MS, MAX_SYSPROXY_GUARD_INTERVAL_SECS, MIN_DELAY_TEST_TIMEOUT_MS,
    MIN_SYSPROXY_GUARD_INTERVAL_SECS,
};
pub use verve_core::config::{MIN_TUN_MTU, generate_controller_secret};
use verve_ui_kit::{DEFAULT_SEED_ARGB, format_hex_seed_color};

/// Legacy viewport breakpoint retained for API compatibility.
pub const NARROW_VIEWPORT_BREAKPOINT_PX: f32 = 820.0;

/// Top-level settings categories covering all 4 domains in `docs/design.zh.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SettingsCategory {
    /// Inbound proxy port, system proxy bypass, TUN core parameters, and privileged service mode.
    #[default]
    Network,
    /// Log level, unified delay, auto-close connections, delay URL/timeout, DNS override, GeoData.
    Kernel,
    /// Theme mode, dynamic seed accent color, UI language, OS login auto-launch, and silent start.
    General,
    /// Local encrypted backup, WebDAV sync & history, log retention, app directories, updates, reset.
    Maintenance,
}

impl SettingsCategory {
    /// All visible settings categories in display order.
    pub const ALL: [Self; 4] = [
        Self::Network,
        Self::Kernel,
        Self::General,
        Self::Maintenance,
    ];

    /// Returns the ordered index (`0..=3`) for directional Shared-Axis X transitions.
    pub const fn category_index(self) -> i8 {
        match self {
            Self::Network => 0,
            Self::Kernel => 1,
            Self::General => 2,
            Self::Maintenance => 3,
        }
    }

    /// Stable string identifier for element keys and segmented controls.
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Kernel => "kernel",
            Self::General => "general",
            Self::Maintenance => "maintenance",
        }
    }

    /// Parses a [`SettingsCategory`] from its stable string identifier.
    pub fn from_id_str(id: &str) -> Option<Self> {
        match id {
            "network" => Some(Self::Network),
            "kernel" => Some(Self::Kernel),
            "general" => Some(Self::General),
            "maintenance" => Some(Self::Maintenance),
            _ => None,
        }
    }

    /// Localized display label for the active `rust-i18n` locale.
    pub fn localized_label(self) -> String {
        match self {
            Self::Network => rust_i18n::t!("settings.category.network").into_owned(),
            Self::Kernel => rust_i18n::t!("settings.category.kernel").into_owned(),
            Self::General => rust_i18n::t!("settings.category.general").into_owned(),
            Self::Maintenance => rust_i18n::t!("settings.category.maintenance").into_owned(),
        }
    }

    pub(super) fn short_label(self) -> String {
        match self {
            Self::Network => rust_i18n::t!("settings.category_short.network").into_owned(),
            Self::Kernel => rust_i18n::t!("settings.category_short.kernel").into_owned(),
            Self::General => rust_i18n::t!("settings.category_short.general").into_owned(),
            Self::Maintenance => rust_i18n::t!("settings.category_short.maintenance").into_owned(),
        }
    }

    /// Material Symbol icon paired with this category.
    pub const fn symbol(self) -> Symbol {
        match self {
            Self::Network => Symbol::ROUTER,
            Self::Kernel => Symbol::TUNE,
            Self::General => Symbol::PALETTE,
            Self::Maintenance => Symbol::SYNC,
        }
    }
}

/// Target application directory opened by Maintenance quick-open buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppDirKind {
    /// Root application data directory (`settings.toml`, `local.toml`).
    Data,
    /// Rotated application log files directory (`logs/`).
    Logs,
    /// Compiled runtime configuration directory (`runtime/`).
    Runtime,
}

/// Last WebDAV connection test status displayed on the WebDAV Sync card.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WebDavTestState {
    /// No connection test has been run in this session.
    #[default]
    Idle,
    /// Most recent connection test succeeded.
    Ok,
    /// Most recent connection test failed with an error detail.
    Failed(String),
}

/// Pure form draft values projected from [`SettingsSlice`] for deterministic input synchronization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsFormSnapshot {
    /// Formatted `mixed-port` text value.
    pub mixed_port: String,
    /// Formatted comma-separated system proxy bypass entries.
    pub bypass: String,
    /// Formatted TUN MTU text value.
    pub tun_mtu: String,
    /// Formatted comma-separated TUN DNS hijack entries.
    pub tun_dns_hijack: String,
    /// Formatted comma-separated TUN excluded CIDR routes.
    pub tun_exclude_routes: String,
    /// Formatted local TUN interface override (empty string for automatic naming).
    pub tun_interface: String,
    /// Formatted uppercase `#RRGGBB` dynamic color seed.
    pub seed_hex: String,
    /// Default HTTP URL used for delay probing.
    pub delay_test_url: String,
    /// Default delay probe timeout in milliseconds.
    pub delay_test_timeout_ms: String,
    /// Curated DNS Fake-IP CIDR range.
    pub dns_fake_ip_range: String,
    /// Curated DNS Fake-IP filter list.
    pub dns_fake_ip_filter: String,
    /// Curated DNS bootstrap nameservers.
    pub dns_default_nameserver: String,
    /// Curated DNS primary nameservers.
    pub dns_nameserver: String,
    /// Curated DNS direct nameservers.
    pub dns_direct_nameserver: String,
    /// Curated DNS fallback nameservers.
    pub dns_fallback: String,
    /// Curated DNS static hosts (`host=ip` per line).
    pub dns_hosts: String,
    /// Machine-local WebDAV base URL.
    pub webdav_url: String,
    /// Machine-local WebDAV username.
    pub webdav_username: String,
    /// Machine-local WebDAV password.
    pub webdav_password: String,
    /// Machine-local WebDAV remote directory.
    pub webdav_remote_dir: String,
    /// Machine-local WebDAV encryption passphrase.
    pub webdav_passphrase: String,
    /// Machine-local WebDAV automatic sync interval in minutes (empty when disabled).
    pub webdav_interval_mins: String,
    /// Opt-in external TCP controller listen socket address.
    pub ext_ctrl_listen_addr: String,
    /// Opt-in external TCP controller shared bearer secret.
    pub ext_ctrl_secret: String,
    /// Opt-in external TCP controller CORS allow origins (comma-separated).
    pub ext_ctrl_cors_origins: String,
    /// Global hotkey shortcut for toggling the main window.
    pub hotkey_toggle_window: String,
    /// Global hotkey shortcut for toggling system proxy.
    pub hotkey_toggle_system_proxy: String,
    /// Global hotkey shortcut for toggling TUN mode.
    pub hotkey_toggle_tun: String,
    /// Global hotkey shortcut for cycling proxy mode.
    pub hotkey_cycle_proxy_mode: String,
    /// Global hotkey shortcut for restarting the kernel.
    pub hotkey_restart_kernel: String,
}

impl SettingsFormSnapshot {
    /// Projects a [`SettingsSlice`] into formatted form text values.
    pub fn from_slice(settings: &SettingsSlice) -> Self {
        let syncable = &settings.syncable;
        let local = &settings.local;
        let active_seed = syncable.theme_seed_color.unwrap_or(DEFAULT_SEED_ARGB);

        Self {
            mixed_port: syncable.mixed_port.to_string(),
            bypass: format_list_entries(&syncable.system_proxy_bypass),
            tun_mtu: syncable.tun.mtu.to_string(),
            tun_dns_hijack: format_list_entries(&syncable.tun.dns_hijack),
            tun_exclude_routes: format_list_entries(&syncable.tun.route_exclude_address),
            tun_interface: local.tun_interface_name.clone().unwrap_or_default(),
            seed_hex: format_hex_seed_color(active_seed),
            delay_test_url: syncable.default_delay_test_url.clone(),
            delay_test_timeout_ms: syncable.default_delay_test_timeout_ms.to_string(),
            dns_fake_ip_range: syncable.dns.fake_ip_range.clone(),
            dns_fake_ip_filter: format_list_entries(&syncable.dns.fake_ip_filter),
            dns_default_nameserver: format_list_entries(&syncable.dns.default_nameserver),
            dns_nameserver: format_list_entries(&syncable.dns.nameserver),
            dns_direct_nameserver: format_list_entries(&syncable.dns.direct_nameserver),
            dns_fallback: format_list_entries(&syncable.dns.fallback),
            dns_hosts: format_hosts_entries(&syncable.dns.hosts),
            webdav_url: local.webdav.url.clone(),
            webdav_username: local.webdav.username.clone(),
            webdav_password: local.webdav.password.clone(),
            webdav_remote_dir: local.webdav.remote_dir.clone(),
            webdav_passphrase: local.webdav.backup_passphrase.clone(),
            webdav_interval_mins: local
                .webdav
                .auto_sync_interval_mins
                .map(|m| m.to_string())
                .unwrap_or_default(),
            ext_ctrl_listen_addr: syncable.external_controller.listen_addr.clone(),
            ext_ctrl_secret: syncable.external_controller.secret.clone(),
            ext_ctrl_cors_origins: format_list_entries(
                &syncable.external_controller.cors_allow_origins,
            ),
            hotkey_toggle_window: syncable.hotkeys.toggle_window.clone().unwrap_or_default(),
            hotkey_toggle_system_proxy: syncable
                .hotkeys
                .toggle_system_proxy
                .clone()
                .unwrap_or_default(),
            hotkey_toggle_tun: syncable.hotkeys.toggle_tun.clone().unwrap_or_default(),
            hotkey_cycle_proxy_mode: syncable
                .hotkeys
                .cycle_proxy_mode
                .clone()
                .unwrap_or_default(),
            hotkey_restart_kernel: syncable.hotkeys.restart_kernel.clone().unwrap_or_default(),
        }
    }
}

/// Splits comma- or newline-separated list entries, trimming whitespace and dropping blanks.
pub fn parse_list_entries(raw: &str) -> Vec<String> {
    raw.split([',', '\n', '\r'])
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Joins list entries into a human-friendly comma-separated string.
pub fn format_list_entries(entries: &[String]) -> String {
    entries.join(", ")
}

/// Parses newline-separated `host=ip` or `host: ip` entries into a deterministic [`BTreeMap`].
pub fn parse_hosts_entries(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let split = trimmed
            .split_once('=')
            .or_else(|| trimmed.split_once(':'))
            .or_else(|| trimmed.split_once(' '));
        if let Some((host, ip)) = split {
            let h = host.trim();
            let v = ip.trim();
            if !h.is_empty() && !v.is_empty() {
                map.insert(h.to_owned(), v.to_owned());
            }
        }
    }
    map
}

/// Formats static DNS hosts entries as newline-separated `host=ip` lines.
pub fn format_hosts_entries(hosts: &BTreeMap<String, String>) -> String {
    hosts
        .iter()
        .map(|(host, ip)| format!("{host}={ip}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Validates a `mixed-port` text field, accepting integers in `1..=65535`.
pub fn validate_mixed_port(raw: &str) -> Option<u16> {
    let parsed = raw.trim().parse::<u16>().ok()?;
    (parsed != 0).then_some(parsed)
}

/// Validates a TUN MTU text field, accepting integers in `1280..=65535`.
pub fn validate_tun_mtu(raw: &str) -> Option<u16> {
    let parsed = raw.trim().parse::<u16>().ok()?;
    (parsed >= MIN_TUN_MTU).then_some(parsed)
}

/// Validates a delay test timeout in milliseconds (`500..=30000`).
pub fn validate_delay_timeout_ms(raw: &str) -> Option<u64> {
    let parsed = raw.trim().parse::<u64>().ok()?;
    (MIN_DELAY_TEST_TIMEOUT_MS..=MAX_DELAY_TEST_TIMEOUT_MS)
        .contains(&parsed)
        .then_some(parsed)
}

/// Validates a System Proxy Guard interval in seconds (`5..=3600`).
pub fn validate_sysproxy_guard_interval_secs(raw: &str) -> Option<u64> {
    let parsed = raw.trim().parse::<u64>().ok()?;
    (MIN_SYSPROXY_GUARD_INTERVAL_SECS..=MAX_SYSPROXY_GUARD_INTERVAL_SECS)
        .contains(&parsed)
        .then_some(parsed)
}

/// Validates an HTTP or HTTPS URL, returning a trimmed string when valid.
pub fn validate_http_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

/// Parses an optional non-negative interval in minutes (`""` or `"0"` -> `Ok(None)`).
pub fn parse_optional_interval_mins(raw: &str) -> Result<Option<u32>, std::num::ParseIntError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = trimmed.parse::<u32>()?;
    Ok((parsed > 0).then_some(parsed))
}

/// Validates and normalizes a TUN network stack identifier (`"mips"`, `"system"`, `"gvisor"`, or `"mixed"`).
pub fn normalize_tun_stack(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mips" => Some("mips"),
        "system" => Some("system"),
        "gvisor" => Some("gvisor"),
        "mixed" => Some("mixed"),
        _ => None,
    }
}

/// Trims an optional input string and collapses blank strings to `None`.
pub fn normalize_optional_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Returns `true` when an input should be synced from backend state without clobbering active edits.
pub fn should_sync_field(
    is_dirty: bool,
    is_focused: bool,
    current_value: &str,
    target_value: &str,
) -> bool {
    !is_dirty && !is_focused && current_value != target_value
}

/// Opens a local directory path or external URL via the safe shell OS launcher.
pub fn open_path_or_url_in_os(target: &str) -> std::io::Result<()> {
    crate::shell::os_open::open_path_or_url(target).map_err(std::io::Error::other)
}

pub(super) fn sync_single_input(
    entity: &Entity<TextFieldState>,
    is_dirty: bool,
    target: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (is_focused, current_value) = {
        let state = entity.read(cx);
        (state.focus_handle(cx).is_focused(window), state.value())
    };
    if should_sync_field(is_dirty, is_focused, current_value.as_ref(), target) {
        let next = target.to_owned();
        entity.update(cx, |state, cx| state.set_value(next, window, cx));
    }
}

pub(super) fn sync_multiline_input(
    entity: &Entity<TextAreaState>,
    is_dirty: bool,
    target: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (is_focused, current_value) = {
        let state = entity.read(cx);
        (state.focus_handle(cx).is_focused(window), state.value())
    };
    if should_sync_field(is_dirty, is_focused, current_value.as_ref(), target) {
        let next = target.to_owned();
        entity.update(cx, |state, cx| state.set_value(next, window, cx));
    }
}

pub(super) fn sync_number_input(
    entity: &Entity<NumberInputState>,
    is_dirty: bool,
    target: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let (is_focused, current_value) = {
        let state = entity.read(cx);
        (state.focus_handle(cx).is_focused(window), state.text(cx))
    };
    if should_sync_field(is_dirty, is_focused, current_value.as_ref(), target) {
        let next = target.to_owned();
        entity.update(cx, |state, cx| state.set_text(next, window, cx));
    }
}

pub(super) fn reset_single_input(
    entity: &Entity<TextFieldState>,
    target: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let next = target.to_owned();
    entity.update(cx, |state, cx| state.set_value(next, window, cx));
}

pub(super) fn reset_multiline_input(
    entity: &Entity<TextAreaState>,
    target: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let next = target.to_owned();
    entity.update(cx, |state, cx| state.set_value(next, window, cx));
}

pub(super) fn reset_number_input(
    entity: &Entity<NumberInputState>,
    target: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let next = target.to_owned();
    entity.update(cx, |state, cx| state.set_text(next, window, cx));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_comma_and_newline_list_entries() {
        assert_eq!(
            parse_list_entries("localhost, 127.0.0.1\n::1,\r\n  *.local ,  "),
            vec!["localhost", "127.0.0.1", "::1", "*.local"]
        );
        assert!(parse_list_entries("  , \n \r\n ").is_empty());
        assert_eq!(
            format_list_entries(&["any:53".into(), "tcp://any:53".into()]),
            "any:53, tcp://any:53"
        );
    }

    #[test]
    fn parses_and_formats_hosts_entries() {
        let parsed = parse_hosts_entries(
            "# comment\napp.local = 127.0.0.1\ncorp.lan: 10.0.0.5\nrouter.home 192.168.1.1\n",
        );
        assert_eq!(
            parsed.get("app.local").map(String::as_str),
            Some("127.0.0.1")
        );
        assert_eq!(parsed.get("corp.lan").map(String::as_str), Some("10.0.0.5"));
        assert_eq!(
            parsed.get("router.home").map(String::as_str),
            Some("192.168.1.1")
        );
        assert_eq!(
            format_hosts_entries(&parsed),
            "app.local=127.0.0.1\ncorp.lan=10.0.0.5\nrouter.home=192.168.1.1"
        );
    }

    #[test]
    fn validates_mixed_port_tun_mtu_delay_timeout_and_intervals() {
        assert_eq!(validate_mixed_port("7897"), Some(7897));
        assert_eq!(validate_mixed_port("0"), None);
        assert_eq!(validate_tun_mtu("1280"), Some(1280));
        assert_eq!(validate_tun_mtu("1279"), None);

        assert_eq!(validate_delay_timeout_ms("500"), Some(500));
        assert_eq!(validate_delay_timeout_ms("5000"), Some(5000));
        assert_eq!(validate_delay_timeout_ms("30000"), Some(30000));
        assert_eq!(validate_delay_timeout_ms("499"), None);
        assert_eq!(validate_delay_timeout_ms("30001"), None);

        assert_eq!(
            validate_http_url("https://dav.example.com/dav"),
            Some("https://dav.example.com/dav".into())
        );
        assert_eq!(validate_http_url("ftp://example.com"), None);

        assert_eq!(parse_optional_interval_mins(""), Ok(None));
        assert_eq!(parse_optional_interval_mins("0"), Ok(None));
        assert_eq!(parse_optional_interval_mins("60"), Ok(Some(60)));
        assert!(parse_optional_interval_mins("abc").is_err());
    }

    #[test]
    fn normalizes_tun_stack_and_optional_text() {
        assert_eq!(normalize_tun_stack("MIPS"), Some("mips"));
        assert_eq!(normalize_tun_stack("System"), Some("system"));
        assert_eq!(normalize_tun_stack(" gvisor "), Some("gvisor"));
        assert_eq!(normalize_tun_stack("MIXED"), Some("mixed"));
        assert_eq!(normalize_tun_stack("lwip"), None);

        assert_eq!(normalize_optional_text(""), None);
        assert_eq!(normalize_optional_text("   \t "), None);
        assert_eq!(normalize_optional_text(" utun9 "), Some("utun9".into()));
    }

    #[test]
    fn projects_settings_slice_and_guards_draft_sync() {
        let mut slice = SettingsSlice::default();
        slice.syncable.mixed_port = 10809;
        slice.syncable.system_proxy_bypass = vec!["localhost".into(), "10.0.0.0/8".into()];
        slice.syncable.tun.mtu = 1500;
        slice.syncable.tun.dns_hijack = vec!["any:53".into(), "tcp://any:53".into()];
        slice.syncable.tun.route_exclude_address = vec!["192.168.0.0/16".into()];
        slice.syncable.theme_seed_color = Some(0xFF4F_5B92);
        slice.syncable.default_delay_test_timeout_ms = 3_500;
        slice.local.tun_interface_name = Some("verve-tun".into());
        slice.local.webdav.url = "https://dav.example.com".into();
        slice.local.webdav.auto_sync_interval_mins = Some(45);

        let snapshot = SettingsFormSnapshot::from_slice(&slice);
        assert_eq!(snapshot.mixed_port, "10809");
        assert_eq!(snapshot.bypass, "localhost, 10.0.0.0/8");
        assert_eq!(snapshot.tun_mtu, "1500");
        assert_eq!(snapshot.tun_dns_hijack, "any:53, tcp://any:53");
        assert_eq!(snapshot.tun_exclude_routes, "192.168.0.0/16");
        assert_eq!(snapshot.tun_interface, "verve-tun");
        assert_eq!(snapshot.seed_hex, "#4F5B92");
        assert_eq!(snapshot.delay_test_timeout_ms, "3500");
        assert_eq!(snapshot.webdav_url, "https://dav.example.com");
        assert_eq!(snapshot.webdav_interval_mins, "45");

        assert!(should_sync_field(false, false, "7897", "10809"));
        assert!(!should_sync_field(true, false, "7897", "10809"));
        assert!(!should_sync_field(false, true, "7897", "10809"));
        assert!(!should_sync_field(false, false, "10809", "10809"));
    }

    #[test]
    fn category_roundtrips_all_four_stable_ids() {
        assert_eq!(SettingsCategory::ALL.len(), 4);
        for category in SettingsCategory::ALL {
            assert_eq!(
                SettingsCategory::from_id_str(category.id_str()),
                Some(category)
            );
        }
        assert_eq!(SettingsCategory::from_id_str("unknown"), None);
    }
}
