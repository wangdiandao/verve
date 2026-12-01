//! Settings feature slice: responsive 4-category navigation and inline forms for
//! Network & Takeover, Kernel & Overrides (with dual-mode DNS + native YAML editor),
//! General & Appearance (with silent start), and Data & Maintenance (encrypted local/WebDAV
//! backup, log retention, app directories, update checks, and reset defaults).

mod dns_sheet;
mod general;
mod kernel;
mod maintenance;
mod network;
mod webdav_sheet;

use std::collections::BTreeMap;
use std::path::PathBuf;

use gpui::{
    App, AppContext, Context, Entity, Focusable, FontWeight, InteractiveElement, IntoElement,
    ParentElement, PathPromptOptions, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, WindowAppearance, div, px,
};
use gpui_material::theme::{CornerShape, LogicalEdges};
use gpui_material::{
    ButtonGroup, ButtonGroupItem, ButtonGroupSelection, NavigationItem, NavigationItems,
    NavigationRail, NavigationRailColors, NavigationRailShapes, RailMode, TextAreaState,
    TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{
    DEFAULT_WEBDAV_REMOTE_DIR, DnsConfig, MAX_DELAY_TEST_TIMEOUT_MS, MIN_DELAY_TEST_TIMEOUT_MS,
    TunConfig, WebDavConfig,
};
use verve_core::{DomainKind, Revision, ServiceControlAction, SettingsSlice, UpdateCheckResult};
use verve_ui_kit::{
    AppearanceMode, DEFAULT_SEED_ARGB, apply_theme, build_material_theme, format_bytes,
    format_hex_seed_color, parse_hex_seed_color, theme_tokens,
};

pub use dns_sheet::{ActiveRuntimePreviewSheet, DnsYamlEditorSheet};
pub use webdav_sheet::WebDavHistorySheet;

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::symbol_icon;
use crate::shell::{ConfirmDialogSpec, ShellHandle, SideSheetSpec};

/// Minimum valid TUN virtual interface MTU (IPv6 floor).
pub const MIN_TUN_MTU: u16 = 1280;

/// Viewport width breakpoint below which the left category rail collapses into a horizontal bar.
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

/// Validates and normalizes a TUN network stack identifier (`"system"`, `"gvisor"`, or `"mixed"`).
pub fn normalize_tun_stack(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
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

/// Opens a local directory path or external URL in the host OS file manager or default browser.
pub fn open_path_or_url_in_os(target: &str) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(target)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(target).spawn()?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(target).spawn()?;
        Ok(())
    }
}

#[derive(Debug, Default)]
struct FieldDirtyFlags {
    mixed_port: bool,
    bypass: bool,
    tun_mtu: bool,
    tun_dns_hijack: bool,
    tun_exclude_routes: bool,
    tun_interface: bool,
    seed_hex: bool,
    delay_test_url: bool,
    delay_test_timeout_ms: bool,
    dns_fake_ip_range: bool,
    dns_fake_ip_filter: bool,
    dns_default_nameserver: bool,
    dns_nameserver: bool,
    dns_direct_nameserver: bool,
    dns_fallback: bool,
    dns_hosts: bool,
    webdav_url: bool,
    webdav_username: bool,
    webdav_password: bool,
    webdav_remote_dir: bool,
    webdav_passphrase: bool,
    webdav_interval_mins: bool,
}

pub(super) struct SettingsFormInputs {
    pub(super) mixed_port: Entity<TextFieldState>,
    pub(super) bypass: Entity<TextAreaState>,
    pub(super) tun_mtu: Entity<TextFieldState>,
    pub(super) tun_dns_hijack: Entity<TextFieldState>,
    pub(super) tun_exclude_routes: Entity<TextFieldState>,
    pub(super) tun_interface: Entity<TextFieldState>,
    pub(super) custom_seed_hex: Entity<TextFieldState>,
    pub(super) delay_test_url: Entity<TextFieldState>,
    pub(super) delay_test_timeout_ms: Entity<TextFieldState>,
    pub(super) dns_fake_ip_range: Entity<TextFieldState>,
    pub(super) dns_fake_ip_filter: Entity<TextFieldState>,
    pub(super) dns_default_nameserver: Entity<TextFieldState>,
    pub(super) dns_nameserver: Entity<TextFieldState>,
    pub(super) dns_direct_nameserver: Entity<TextFieldState>,
    pub(super) dns_fallback: Entity<TextFieldState>,
    pub(super) dns_hosts: Entity<TextAreaState>,
    pub(super) local_backup_passphrase: Entity<TextFieldState>,
    pub(super) local_backup_path: Entity<TextFieldState>,
    pub(super) webdav_url: Entity<TextFieldState>,
    pub(super) webdav_username: Entity<TextFieldState>,
    pub(super) webdav_password: Entity<TextFieldState>,
    pub(super) webdav_remote_dir: Entity<TextFieldState>,
    pub(super) webdav_passphrase: Entity<TextFieldState>,
    pub(super) webdav_interval_mins: Entity<TextFieldState>,
    _subscriptions: Vec<Subscription>,
}

/// Vertical feature view projecting [`SettingsSlice`] and [`verve_core::RuntimeSlice`]
/// across all four settings categories (`Network`, `Kernel`, `General`, `Maintenance`).
pub struct SettingsView {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    active_category: SettingsCategory,
    scroll: ScrollHandle,
    inputs: Option<SettingsFormInputs>,
    dirty: FieldDirtyFlags,
    synced_settings_revision: Revision,
    synced_locale: String,
    mixed_port_error: Option<String>,
    tun_mtu_error: Option<String>,
    seed_hex_error: Option<String>,
    delay_url_error: Option<String>,
    delay_timeout_error: Option<String>,
    local_backup_passphrase_error: Option<String>,
    local_backup_path_error: Option<String>,
    webdav_url_error: Option<String>,
    webdav_interval_error: Option<String>,
    geodata_updating: bool,
    local_backup_busy: bool,
    webdav_testing: bool,
    webdav_backing_up: bool,
    webdav_test_state: WebDavTestState,
    checking_updates: bool,
    update_check_result: Option<UpdateCheckResult>,
    _store_sub: Subscription,
}

impl SettingsView {
    /// Creates a new [`SettingsView`] subscribed to `Settings` and `Runtime` slice updates.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_sub = cx.subscribe(&store, |_, _, ev: &DomainChanged, cx| {
            if matches!(ev.0, DomainKind::Settings | DomainKind::Runtime) {
                cx.notify();
            }
        });
        Self {
            store,
            commands,
            shell,
            active_category: SettingsCategory::Network,
            scroll: ScrollHandle::new(),
            inputs: None,
            dirty: FieldDirtyFlags::default(),
            synced_settings_revision: 0,
            synced_locale: String::new(),
            mixed_port_error: None,
            tun_mtu_error: None,
            seed_hex_error: None,
            delay_url_error: None,
            delay_timeout_error: None,
            local_backup_passphrase_error: None,
            local_backup_path_error: None,
            webdav_url_error: None,
            webdav_interval_error: None,
            geodata_updating: false,
            local_backup_busy: false,
            webdav_testing: false,
            webdav_backing_up: false,
            webdav_test_state: WebDavTestState::Idle,
            checking_updates: false,
            update_check_result: None,
            _store_sub: store_sub,
        }
    }

    /// Returns the currently selected [`SettingsCategory`].
    pub const fn active_category(&self) -> SettingsCategory {
        self.active_category
    }

    /// Switches the active settings category and resets scroll offset.
    pub fn select_category(&mut self, category: SettingsCategory, cx: &mut Context<Self>) {
        if self.active_category == category {
            return;
        }
        self.active_category = category;
        self.scroll.set_offset(gpui::Point::default());
        cx.notify();
    }

    /// Returns the inline validation error for `mixed-port`, if any.
    pub fn mixed_port_error(&self) -> Option<&str> {
        self.mixed_port_error.as_deref()
    }

    /// Returns the inline validation error for TUN MTU, if any.
    pub fn tun_mtu_error(&self) -> Option<&str> {
        self.tun_mtu_error.as_deref()
    }

    /// Returns the inline validation error for the custom HEX seed color, if any.
    pub fn seed_hex_error(&self) -> Option<&str> {
        self.seed_hex_error.as_deref()
    }

    /// Returns the inline validation error for the delay test timeout, if any.
    pub fn delay_timeout_error(&self) -> Option<&str> {
        self.delay_timeout_error.as_deref()
    }

    /// Returns the latest update check result, if [`Self::check_for_updates`] has completed.
    pub fn update_check_result(&self) -> Option<&UpdateCheckResult> {
        self.update_check_result.as_ref()
    }

    /// Returns the most recent WebDAV test status.
    pub fn webdav_test_state(&self) -> &WebDavTestState {
        &self.webdav_test_state
    }

    /// Updates the `mixed-port` draft input programmatically (primarily for headless tests).
    pub fn set_mixed_port_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_inputs(window, cx);
        if let Some(inputs) = &self.inputs {
            let value = value.into();
            inputs
                .mixed_port
                .update(cx, |state, cx| state.set_value(value, window, cx));
            self.dirty.mixed_port = true;
            self.mixed_port_error = None;
            cx.notify();
        }
    }

    /// Updates the system proxy bypass draft input programmatically.
    pub fn set_bypass_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_inputs(window, cx);
        if let Some(inputs) = &self.inputs {
            let value = value.into();
            inputs
                .bypass
                .update(cx, |state, cx| state.set_value(value, window, cx));
            self.dirty.bypass = true;
            cx.notify();
        }
    }

    /// Updates the TUN MTU draft input programmatically.
    pub fn set_tun_mtu_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_inputs(window, cx);
        if let Some(inputs) = &self.inputs {
            let value = value.into();
            inputs
                .tun_mtu
                .update(cx, |state, cx| state.set_value(value, window, cx));
            self.dirty.tun_mtu = true;
            self.tun_mtu_error = None;
            cx.notify();
        }
    }

    /// Updates the TUN DNS hijack draft input programmatically.
    pub fn set_tun_dns_hijack_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_inputs(window, cx);
        if let Some(inputs) = &self.inputs {
            let value = value.into();
            inputs
                .tun_dns_hijack
                .update(cx, |state, cx| state.set_value(value, window, cx));
            self.dirty.tun_dns_hijack = true;
            cx.notify();
        }
    }

    /// Updates the TUN exclude routes draft input programmatically.
    pub fn set_tun_exclude_routes_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_inputs(window, cx);
        if let Some(inputs) = &self.inputs {
            let value = value.into();
            inputs
                .tun_exclude_routes
                .update(cx, |state, cx| state.set_value(value, window, cx));
            self.dirty.tun_exclude_routes = true;
            cx.notify();
        }
    }

    /// Updates the local TUN interface name draft input programmatically.
    pub fn set_tun_interface_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_inputs(window, cx);
        if let Some(inputs) = &self.inputs {
            let value = value.into();
            inputs
                .tun_interface
                .update(cx, |state, cx| state.set_value(value, window, cx));
            self.dirty.tun_interface = true;
            cx.notify();
        }
    }

    /// Updates the custom HEX seed color draft input programmatically.
    pub fn set_custom_seed_hex_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_inputs(window, cx);
        if let Some(inputs) = &self.inputs {
            let value = value.into();
            inputs
                .custom_seed_hex
                .update(cx, |state, cx| state.set_value(value, window, cx));
            self.dirty.seed_hex = true;
            self.seed_hex_error = None;
            cx.notify();
        }
    }

    /// Updates the delay test timeout draft input programmatically.
    pub fn set_delay_timeout_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_inputs(window, cx);
        if let Some(inputs) = &self.inputs {
            let value = value.into();
            inputs
                .delay_test_timeout_ms
                .update(cx, |state, cx| state.set_value(value, window, cx));
            self.dirty.delay_test_timeout_ms = true;
            self.delay_timeout_error = None;
            cx.notify();
        }
    }

    /// Updates the local backup passphrase & path drafts programmatically (used by tests).
    pub fn set_local_backup_drafts(
        &mut self,
        passphrase: impl Into<SharedString>,
        path: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_inputs(window, cx);
        if let Some(inputs) = &self.inputs {
            let passphrase = passphrase.into();
            let path = path.into();
            inputs
                .local_backup_passphrase
                .update(cx, |state, cx| state.set_value(passphrase, window, cx));
            inputs
                .local_backup_path
                .update(cx, |state, cx| state.set_value(path, window, cx));
            self.local_backup_passphrase_error = None;
            self.local_backup_path_error = None;
            cx.notify();
        }
    }

    /// Updates WebDAV URL and passphrase drafts programmatically (used by tests).
    pub fn set_webdav_drafts(
        &mut self,
        url: impl Into<SharedString>,
        passphrase: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_inputs(window, cx);
        if let Some(inputs) = &self.inputs {
            let url = url.into();
            let passphrase = passphrase.into();
            inputs
                .webdav_url
                .update(cx, |state, cx| state.set_value(url, window, cx));
            inputs
                .webdav_passphrase
                .update(cx, |state, cx| state.set_value(passphrase, window, cx));
            self.dirty.webdav_url = true;
            self.dirty.webdav_passphrase = true;
            self.webdav_url_error = None;
            cx.notify();
        }
    }

    /// Validates inbound port & bypass inputs and dispatches [`CommandDispatcher::update_network_settings`].
    pub fn apply_network_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.ensure_inputs(window, cx);
        let Some(inputs) = &self.inputs else {
            return false;
        };

        let port_raw = inputs.mixed_port.read(cx).value();
        let Some(port) = validate_mixed_port(port_raw.as_ref()) else {
            self.mixed_port_error =
                Some(rust_i18n::t!("settings.network.mixed_port_invalid").into_owned());
            cx.notify();
            return false;
        };

        let bypass_raw = inputs.bypass.read(cx).value();
        let bypass = parse_list_entries(bypass_raw.as_ref());
        let formatted_bypass = format_list_entries(&bypass);

        let syncable = self.store.read(cx).settings().syncable.clone();
        self.mixed_port_error = None;
        self.dirty.mixed_port = false;
        self.dirty.bypass = false;

        inputs.mixed_port.update(cx, |state, cx| {
            state.set_value(port.to_string(), window, cx)
        });
        inputs.bypass.update(cx, |state, cx| {
            state.set_value(formatted_bypass, window, cx)
        });

        self.commands
            .update_network_settings(port, syncable.allow_lan, syncable.ipv6, bypass);
        self.commands
            .notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
        cx.notify();
        true
    }

    /// Resets the system proxy bypass list to empty (system default) and persists immediately.
    pub fn reset_bypass(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_inputs(window, cx);
        if let Some(inputs) = &self.inputs {
            inputs
                .bypass
                .update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.dirty.bypass = false;

        let syncable = self.store.read(cx).settings().syncable.clone();
        self.commands.update_network_settings(
            syncable.mixed_port,
            syncable.allow_lan,
            syncable.ipv6,
            Vec::new(),
        );
        self.commands
            .notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
        cx.notify();
    }

    /// Validates TUN form fields and dispatches [`CommandDispatcher::update_tun_settings`].
    pub fn apply_tun_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.ensure_inputs(window, cx);
        let Some(inputs) = &self.inputs else {
            return false;
        };

        let mtu_raw = inputs.tun_mtu.read(cx).value();
        let Some(mtu) = validate_tun_mtu(mtu_raw.as_ref()) else {
            self.tun_mtu_error = Some(rust_i18n::t!("settings.tun.mtu_invalid").into_owned());
            cx.notify();
            return false;
        };

        let dns_hijack = parse_list_entries(inputs.tun_dns_hijack.read(cx).value().as_ref());
        let route_exclude_address =
            parse_list_entries(inputs.tun_exclude_routes.read(cx).value().as_ref());
        let tun_interface_name =
            normalize_optional_text(inputs.tun_interface.read(cx).value().as_ref());

        let current_tun = self.store.read(cx).settings().syncable.tun.clone();
        let stack = normalize_tun_stack(&current_tun.stack)
            .unwrap_or("mixed")
            .to_owned();

        let next_tun = TunConfig {
            stack,
            auto_route: current_tun.auto_route,
            strict_route: current_tun.strict_route,
            dns_hijack: dns_hijack.clone(),
            mtu,
            route_exclude_address: route_exclude_address.clone(),
        };

        self.tun_mtu_error = None;
        self.dirty.tun_mtu = false;
        self.dirty.tun_dns_hijack = false;
        self.dirty.tun_exclude_routes = false;
        self.dirty.tun_interface = false;

        inputs
            .tun_mtu
            .update(cx, |state, cx| state.set_value(mtu.to_string(), window, cx));
        inputs.tun_dns_hijack.update(cx, |state, cx| {
            state.set_value(format_list_entries(&dns_hijack), window, cx)
        });
        inputs.tun_exclude_routes.update(cx, |state, cx| {
            state.set_value(format_list_entries(&route_exclude_address), window, cx)
        });
        inputs.tun_interface.update(cx, |state, cx| {
            state.set_value(tun_interface_name.clone().unwrap_or_default(), window, cx)
        });

        self.commands
            .update_tun_settings(next_tun, tun_interface_name);
        self.commands
            .notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
        cx.notify();
        true
    }

    /// Populates [`TunConfig::safe_defaults()`], clears interface override, and persists immediately.
    pub fn apply_tun_safe_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_inputs(window, cx);
        let defaults = TunConfig::safe_defaults();

        if let Some(inputs) = &self.inputs {
            inputs.tun_mtu.update(cx, |state, cx| {
                state.set_value(defaults.mtu.to_string(), window, cx)
            });
            inputs.tun_dns_hijack.update(cx, |state, cx| {
                state.set_value(format_list_entries(&defaults.dns_hijack), window, cx)
            });
            inputs.tun_exclude_routes.update(cx, |state, cx| {
                state.set_value(
                    format_list_entries(&defaults.route_exclude_address),
                    window,
                    cx,
                )
            });
            inputs
                .tun_interface
                .update(cx, |state, cx| state.set_value("", window, cx));
        }

        self.tun_mtu_error = None;
        self.dirty.tun_mtu = false;
        self.dirty.tun_dns_hijack = false;
        self.dirty.tun_exclude_routes = false;
        self.dirty.tun_interface = false;

        self.commands.update_tun_settings(defaults, None);
        self.commands
            .notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
        cx.notify();
    }

    /// Validates kernel delay URL/timeout inputs and dispatches [`CommandDispatcher::update_kernel_settings`].
    pub fn apply_kernel_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.ensure_inputs(window, cx);
        let Some(inputs) = &self.inputs else {
            return false;
        };

        let url_raw = inputs.delay_test_url.read(cx).value();
        let Some(delay_url) = validate_http_url(url_raw.as_ref()) else {
            self.delay_url_error =
                Some(rust_i18n::t!("settings.kernel.delay_url_invalid").into_owned());
            cx.notify();
            return false;
        };

        let timeout_raw = inputs.delay_test_timeout_ms.read(cx).value();
        let Some(timeout_ms) = validate_delay_timeout_ms(timeout_raw.as_ref()) else {
            self.delay_timeout_error =
                Some(rust_i18n::t!("settings.kernel.delay_timeout_invalid").into_owned());
            cx.notify();
            return false;
        };

        let syncable = self.store.read(cx).settings().syncable.clone();
        self.delay_url_error = None;
        self.delay_timeout_error = None;
        self.dirty.delay_test_url = false;
        self.dirty.delay_test_timeout_ms = false;

        inputs.delay_test_url.update(cx, |state, cx| {
            state.set_value(delay_url.clone(), window, cx)
        });
        inputs.delay_test_timeout_ms.update(cx, |state, cx| {
            state.set_value(timeout_ms.to_string(), window, cx)
        });

        self.commands.update_kernel_settings(
            syncable.log_level,
            syncable.unified_delay,
            syncable.auto_close_connections,
            delay_url,
            timeout_ms,
        );
        self.commands
            .notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
        cx.notify();
        true
    }

    /// Persists curated DNS form inputs into `SyncableConfig::dns`.
    pub fn apply_dns_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.ensure_inputs(window, cx);
        let Some(inputs) = &self.inputs else {
            return false;
        };

        let current_dns = self.store.read(cx).settings().syncable.dns.clone();
        let fake_ip_range = inputs.dns_fake_ip_range.read(cx).value().trim().to_owned();
        let fake_ip_filter =
            parse_list_entries(inputs.dns_fake_ip_filter.read(cx).value().as_ref());
        let default_nameserver =
            parse_list_entries(inputs.dns_default_nameserver.read(cx).value().as_ref());
        let nameserver = parse_list_entries(inputs.dns_nameserver.read(cx).value().as_ref());
        let direct_nameserver =
            parse_list_entries(inputs.dns_direct_nameserver.read(cx).value().as_ref());
        let fallback = parse_list_entries(inputs.dns_fallback.read(cx).value().as_ref());
        let hosts = parse_hosts_entries(inputs.dns_hosts.read(cx).value().as_ref());

        let next_dns = DnsConfig {
            enabled: current_dns.enabled,
            mode: "form".into(),
            enhanced_mode: current_dns.enhanced_mode,
            fake_ip_range,
            fake_ip_filter,
            default_nameserver,
            nameserver,
            direct_nameserver,
            fallback,
            hosts,
            raw_yaml: current_dns.raw_yaml,
        };

        self.dirty.dns_fake_ip_range = false;
        self.dirty.dns_fake_ip_filter = false;
        self.dirty.dns_default_nameserver = false;
        self.dirty.dns_nameserver = false;
        self.dirty.dns_direct_nameserver = false;
        self.dirty.dns_fallback = false;
        self.dirty.dns_hosts = false;

        self.commands.update_dns_settings(next_dns);
        self.commands
            .notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
        cx.notify();
        true
    }

    /// Resets curated DNS fields to [`DnsConfig::safe_defaults()`], keeping current enabled flag.
    pub fn apply_dns_safe_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_inputs(window, cx);
        let was_enabled = self.store.read(cx).settings().syncable.dns.enabled;
        let mut defaults = DnsConfig::safe_defaults();
        defaults.enabled = was_enabled;

        if let Some(inputs) = &self.inputs {
            inputs.dns_fake_ip_range.update(cx, |state, cx| {
                state.set_value(defaults.fake_ip_range.clone(), window, cx)
            });
            inputs.dns_fake_ip_filter.update(cx, |state, cx| {
                state.set_value(format_list_entries(&defaults.fake_ip_filter), window, cx)
            });
            inputs.dns_default_nameserver.update(cx, |state, cx| {
                state.set_value(
                    format_list_entries(&defaults.default_nameserver),
                    window,
                    cx,
                )
            });
            inputs.dns_nameserver.update(cx, |state, cx| {
                state.set_value(format_list_entries(&defaults.nameserver), window, cx)
            });
            inputs.dns_direct_nameserver.update(cx, |state, cx| {
                state.set_value(format_list_entries(&defaults.direct_nameserver), window, cx)
            });
            inputs.dns_fallback.update(cx, |state, cx| {
                state.set_value(format_list_entries(&defaults.fallback), window, cx)
            });
            inputs
                .dns_hosts
                .update(cx, |state, cx| state.set_value("", window, cx));
        }

        self.dirty.dns_fake_ip_range = false;
        self.dirty.dns_fake_ip_filter = false;
        self.dirty.dns_default_nameserver = false;
        self.dirty.dns_nameserver = false;
        self.dirty.dns_direct_nameserver = false;
        self.dirty.dns_fallback = false;
        self.dirty.dns_hosts = false;

        self.commands.update_dns_settings(defaults);
        self.commands
            .notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
        cx.notify();
    }

    /// Opens the scoped 680px `verve-editor` [`DnsYamlEditorSheet`] side sheet.
    pub fn open_dns_yaml_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let commands = self.commands.clone();
        let sheet = cx.new(|cx| DnsYamlEditorSheet::new(store, commands, window, cx));
        let spec = SideSheetSpec::new(
            rust_i18n::t!("settings.dns.yaml_sheet_title").into_owned(),
            sheet.into(),
        )
        .width(px(680.0));
        self.shell.open_sheet(spec, window, cx);
    }

    /// Opens the scoped 680px read-only [`ActiveRuntimePreviewSheet`] side sheet.
    pub fn open_active_yaml_preview(&self, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands.clone();
        let sheet = cx.new(|cx| ActiveRuntimePreviewSheet::new(commands, window, cx));
        let spec = SideSheetSpec::new(
            rust_i18n::t!("settings.kernel.active_yaml_title").into_owned(),
            sheet.into(),
        )
        .width(px(680.0));
        self.shell.open_sheet(spec, window, cx);
    }

    /// Triggers an online kernel GeoData update with inline loading spinner protection.
    pub fn trigger_update_geodata(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.geodata_updating {
            return;
        }
        self.geodata_updating = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_update_geodata().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.geodata_updating = false;
                        match res {
                            Ok(()) => {
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.kernel.geodata_updated_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.commands.notify_error(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    /// Opens an OS file picker to select an existing `.verve-backup` archive path.
    pub fn browse_local_backup_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let Ok(Ok(Some(paths))) = receiver.await else {
                    return;
                };
                if let Some(path) = paths.into_iter().next() {
                    let path_str = path.to_string_lossy().into_owned();
                    let _ = cx.update(|window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if let Some(inputs) = &this.inputs {
                                inputs.local_backup_path.update(cx, |state, cx| {
                                    state.set_value(path_str, window, cx);
                                });
                            }
                            this.local_backup_path_error = None;
                            cx.notify();
                        });
                    });
                }
            })
            .detach();
    }

    /// Validates passphrase & path (defaulting to `<backups_dir>/verve-backup.verve-backup`
    /// if path is blank) and exports an encrypted local backup archive.
    pub fn export_local_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.local_backup_busy {
            return false;
        }
        self.ensure_inputs(window, cx);
        let Some(inputs) = &self.inputs else {
            return false;
        };

        let passphrase = inputs.local_backup_passphrase.read(cx).value().to_string();
        if passphrase.is_empty() {
            self.local_backup_passphrase_error = Some(
                rust_i18n::t!("settings.maintenance.local_backup.passphrase_required").into_owned(),
            );
            cx.notify();
            return false;
        }

        let explicit_path = inputs.local_backup_path.read(cx).value().trim().to_owned();
        self.local_backup_passphrase_error = None;
        self.local_backup_path_error = None;
        self.local_backup_busy = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let target_path = if !explicit_path.is_empty() {
                    PathBuf::from(explicit_path)
                } else {
                    match commands.request_get_app_directories().await {
                        Ok(dirs) => {
                            let ts = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0);
                            dirs.backups_dir
                                .join(format!("verve-backup-{ts}.verve-backup"))
                        }
                        Err(err) => {
                            let _ = cx.update(|_, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.local_backup_busy = false;
                                    this.commands.notify_error(err.to_string());
                                    cx.notify();
                                });
                            });
                            return;
                        }
                    }
                };

                let res = commands
                    .request_export_local_backup(target_path.clone(), passphrase)
                    .await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.local_backup_busy = false;
                        match res {
                            Ok(meta) => {
                                if let Some(inputs) = &this.inputs {
                                    let saved_path = target_path.to_string_lossy().into_owned();
                                    inputs.local_backup_path.update(cx, |state, cx| {
                                        state.set_value(saved_path, window, cx);
                                    });
                                }
                                let size = format_bytes(meta.size_bytes);
                                this.commands.notify_info(
                                    rust_i18n::t!(
                                        "settings.maintenance.local_backup.exported_toast",
                                        size = size.as_str()
                                    )
                                    .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.commands.notify_error(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Validates passphrase & path and opens a destructive confirmation dialog before restoring.
    pub fn request_restore_local_backup(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.ensure_inputs(window, cx);
        let Some(inputs) = &self.inputs else {
            return false;
        };

        let passphrase = inputs.local_backup_passphrase.read(cx).value().to_string();
        if passphrase.is_empty() {
            self.local_backup_passphrase_error = Some(
                rust_i18n::t!("settings.maintenance.local_backup.passphrase_required").into_owned(),
            );
            cx.notify();
            return false;
        }

        let path_str = inputs.local_backup_path.read(cx).value().trim().to_owned();
        if path_str.is_empty() {
            self.local_backup_path_error =
                Some(rust_i18n::t!("settings.maintenance.local_backup.path_required").into_owned());
            cx.notify();
            return false;
        }

        self.local_backup_passphrase_error = None;
        self.local_backup_path_error = None;
        cx.notify();

        let weak = cx.weak_entity();
        let src_path = PathBuf::from(path_str);
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!("settings.maintenance.local_backup.restore_confirm_title").into_owned(),
            rust_i18n::t!("settings.maintenance.local_backup.restore_confirm_desc").into_owned(),
            rust_i18n::t!("settings.maintenance.local_backup.restore_confirm_btn").into_owned(),
            move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.execute_restore_local_backup(
                        src_path.clone(),
                        passphrase.clone(),
                        window,
                        cx,
                    );
                });
            },
        )
        .destructive(true);
        self.shell.open_confirm(spec, window, cx);
        true
    }

    fn execute_restore_local_backup(
        &mut self,
        src_path: PathBuf,
        passphrase: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.local_backup_busy = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_restore_local_backup(src_path, passphrase)
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.local_backup_busy = false;
                        match res {
                            Ok(()) => {
                                this.sync_appearance_from_store(cx);
                                this.commands.notify_info(
                                    rust_i18n::t!(
                                        "settings.maintenance.local_backup.restored_toast"
                                    )
                                    .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.commands.notify_error(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    fn collect_webdav_config_from_form(
        &mut self,
        enabled_override: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<WebDavConfig> {
        self.ensure_inputs(window, cx);
        let inputs = self.inputs.as_ref()?;

        let current_enabled = self.store.read(cx).settings().local.webdav.enabled;
        let enabled = enabled_override.unwrap_or(current_enabled);
        let url_raw = inputs.webdav_url.read(cx).value().trim().to_owned();
        if (!url_raw.is_empty() || enabled) && validate_http_url(&url_raw).is_none() {
            self.webdav_url_error =
                Some(rust_i18n::t!("settings.maintenance.webdav.url_invalid").into_owned());
            cx.notify();
            return None;
        }

        let interval_raw = inputs.webdav_interval_mins.read(cx).value();
        let Ok(auto_sync_interval_mins) = parse_optional_interval_mins(interval_raw.as_ref())
        else {
            self.webdav_interval_error =
                Some(rust_i18n::t!("settings.maintenance.webdav.interval_invalid").into_owned());
            cx.notify();
            return None;
        };

        let remote_dir = {
            let trimmed = inputs.webdav_remote_dir.read(cx).value().trim().to_owned();
            if trimmed.is_empty() {
                DEFAULT_WEBDAV_REMOTE_DIR.to_owned()
            } else {
                trimmed
            }
        };

        self.webdav_url_error = None;
        self.webdav_interval_error = None;

        Some(WebDavConfig {
            enabled,
            url: url_raw,
            username: inputs.webdav_username.read(cx).value().trim().to_owned(),
            password: inputs.webdav_password.read(cx).value().to_string(),
            remote_dir,
            backup_passphrase: inputs.webdav_passphrase.read(cx).value().to_string(),
            auto_sync_interval_mins,
        })
    }

    /// Toggles scheduled WebDAV auto-sync and validates/persists the current WebDAV form.
    pub fn toggle_webdav_enabled(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(cfg) = self.collect_webdav_config_from_form(Some(enabled), window, cx) else {
            return false;
        };
        self.clear_webdav_dirty();
        self.commands.update_webdav_settings(cfg);
        cx.notify();
        true
    }

    /// Validates and persists the WebDAV configuration form into `local.toml`.
    pub fn save_webdav_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(cfg) = self.collect_webdav_config_from_form(None, window, cx) else {
            return false;
        };
        self.clear_webdav_dirty();
        self.commands.update_webdav_settings(cfg);
        self.commands
            .notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
        cx.notify();
        true
    }

    /// Tests connectivity against the current WebDAV form configuration.
    pub fn test_webdav_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.webdav_testing {
            return false;
        }
        let Some(cfg) = self.collect_webdav_config_from_form(None, window, cx) else {
            return false;
        };
        if cfg.url.is_empty() {
            self.webdav_url_error =
                Some(rust_i18n::t!("settings.maintenance.webdav.url_invalid").into_owned());
            cx.notify();
            return false;
        }

        self.webdav_testing = true;
        self.webdav_test_state = WebDavTestState::Idle;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_test_webdav_connection(cfg).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.webdav_testing = false;
                        match res {
                            Ok(()) => {
                                this.webdav_test_state = WebDavTestState::Ok;
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.maintenance.webdav.test_ok_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.webdav_test_state = WebDavTestState::Failed(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Saves WebDAV settings and immediately uploads an encrypted snapshot.
    pub fn backup_webdav_now(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.webdav_backing_up {
            return false;
        }
        let Some(cfg) = self.collect_webdav_config_from_form(None, window, cx) else {
            return false;
        };
        let passphrase = cfg.backup_passphrase.clone();
        self.clear_webdav_dirty();
        self.webdav_backing_up = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                if let Err(err) = commands.request_update_webdav_settings(cfg).await {
                    let _ = cx.update(|_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.webdav_backing_up = false;
                            this.commands.notify_error(err.to_string());
                            cx.notify();
                        });
                    });
                    return;
                }
                let res = commands
                    .request_webdav_backup_now((!passphrase.is_empty()).then_some(passphrase))
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.webdav_backing_up = false;
                        match res {
                            Ok(meta) => {
                                let size = format_bytes(meta.size_bytes);
                                this.commands.notify_info(
                                    rust_i18n::t!(
                                        "settings.maintenance.webdav.backup_ok_toast",
                                        id = meta.id.as_str(),
                                        size = size.as_str()
                                    )
                                    .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.commands.notify_error(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Opens the scoped 480px [`WebDavHistorySheet`] side sheet listing remote snapshots.
    pub fn open_webdav_history_sheet(&self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let commands = self.commands.clone();
        let shell = self.shell.clone();
        let sheet = cx.new(|cx| WebDavHistorySheet::new(store, commands, shell, window, cx));
        let spec = SideSheetSpec::new(
            rust_i18n::t!("settings.maintenance.webdav.history_title").into_owned(),
            sheet.into(),
        )
        .width(px(480.0));
        self.shell.open_sheet(spec, window, cx);
    }

    /// Persists automatic log retention days and runs immediate expired log cleanup.
    pub fn apply_log_retention_days(
        &mut self,
        days: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let commands = self.commands.clone();
        window
            .spawn(cx, async move |_| {
                match commands.request_set_log_retention_days(days).await {
                    Ok(deleted) if deleted > 0 => {
                        commands.notify_info(
                            rust_i18n::t!(
                                "settings.maintenance.logs_dirs.cleanup_done_toast",
                                count = deleted
                            )
                            .into_owned(),
                        );
                    }
                    Ok(_) => {
                        commands.notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
                    }
                    Err(err) => {
                        commands.notify_error(err.to_string());
                    }
                }
            })
            .detach();
    }

    /// Immediately cleans up expired log files and displays a summary toast.
    pub fn cleanup_logs_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands.clone();
        window
            .spawn(cx, async move |_| {
                match commands.request_cleanup_logs_now().await {
                    Ok(deleted) => {
                        commands.notify_info(
                            rust_i18n::t!(
                                "settings.maintenance.logs_dirs.cleanup_done_toast",
                                count = deleted
                            )
                            .into_owned(),
                        );
                    }
                    Err(err) => {
                        commands.notify_error(err.to_string());
                    }
                }
            })
            .detach();
    }

    /// Resolves and opens one of Verve's managed application directories in the host OS file manager.
    pub fn open_app_directory(
        &self,
        kind: AppDirKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let commands = self.commands.clone();
        window
            .spawn(cx, async move |_| {
                match commands.request_get_app_directories().await {
                    Ok(dirs) => {
                        let target = match kind {
                            AppDirKind::Data => dirs.data_dir,
                            AppDirKind::Logs => dirs.logs_dir,
                            AppDirKind::Runtime => dirs.runtime_dir,
                        };
                        if let Err(err) = open_path_or_url_in_os(&target.to_string_lossy()) {
                            commands.notify_error(
                                rust_i18n::t!(
                                    "settings.maintenance.logs_dirs.open_dir_error",
                                    error = err.to_string()
                                )
                                .into_owned(),
                            );
                        }
                    }
                    Err(err) => {
                        commands.notify_error(err.to_string());
                    }
                }
            })
            .detach();
    }

    /// Queries upstream GitHub Releases for a newer version of Verve.
    pub fn check_for_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.checking_updates {
            return;
        }
        self.checking_updates = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_check_for_updates().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.checking_updates = false;
                        match res {
                            Ok(result) => {
                                this.update_check_result = Some(result);
                            }
                            Err(err) => {
                                this.commands.notify_error(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    /// Opens the destructive confirmation dialog before resetting settings to safe defaults.
    pub fn request_reset_default_settings(&self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!("settings.maintenance.updates_reset.reset_confirm_title").into_owned(),
            rust_i18n::t!("settings.maintenance.updates_reset.reset_confirm_desc").into_owned(),
            rust_i18n::t!("settings.maintenance.updates_reset.reset_confirm_btn").into_owned(),
            move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.execute_reset_default_settings(window, cx);
                });
            },
        )
        .destructive(true);
        self.shell.open_confirm(spec, window, cx);
    }

    fn execute_reset_default_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_reset_default_settings(true).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| match res {
                        Ok(()) => {
                            this.dirty = FieldDirtyFlags::default();
                            this.sync_appearance_from_store(cx);
                            this.commands.notify_info(
                                rust_i18n::t!(
                                    "settings.maintenance.updates_reset.reset_done_toast"
                                )
                                .into_owned(),
                            );
                            cx.notify();
                        }
                        Err(err) => {
                            this.commands.notify_error(err.to_string());
                        }
                    });
                });
            })
            .detach();
    }

    fn sync_appearance_from_store(&self, cx: &mut App) {
        let syncable = self.store.read(cx).settings().syncable.clone();
        crate::i18n::apply_locale(&syncable.locale);
        let mode =
            AppearanceMode::from_config_str(&syncable.theme_mode).unwrap_or(AppearanceMode::System);
        let system_dark = matches!(
            cx.window_appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        apply_theme(
            build_material_theme(
                mode,
                syncable.theme_seed_color.or(Some(DEFAULT_SEED_ARGB)),
                system_dark,
            ),
            cx,
        );
        cx.refresh_windows();
    }

    fn clear_webdav_dirty(&mut self) {
        self.dirty.webdav_url = false;
        self.dirty.webdav_username = false;
        self.dirty.webdav_password = false;
        self.dirty.webdav_remote_dir = false;
        self.dirty.webdav_passphrase = false;
        self.dirty.webdav_interval_mins = false;
    }

    /// Opens the destructive confirmation dialog before uninstalling `verve-service`.
    pub fn request_service_uninstall(&self, window: &mut Window, cx: &mut App) {
        let commands = self.commands.clone();
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!("settings.service.uninstall_confirm_title").into_owned(),
            rust_i18n::t!("settings.service.uninstall_confirm_desc").into_owned(),
            rust_i18n::t!("settings.service.uninstall").into_owned(),
            move |_, _| {
                commands.service_action(ServiceControlAction::Uninstall);
            },
        )
        .destructive(true);
        self.shell.open_confirm(spec, window, cx);
    }

    /// Applies an [`AppearanceMode`] live and persists it through [`CommandDispatcher`].
    pub fn apply_theme_mode(&self, mode: AppearanceMode, cx: &mut App) {
        let syncable = self.store.read(cx).settings().syncable.clone();
        let active_seed = syncable.theme_seed_color.or(Some(DEFAULT_SEED_ARGB));
        let system_dark = matches!(
            cx.window_appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        apply_theme(build_material_theme(mode, active_seed, system_dark), cx);
        self.commands.set_theme_mode(mode.as_config_str());
    }

    /// Applies an optional ARGB dynamic seed color live, syncs the HEX input, and persists it.
    pub fn apply_seed_color(
        &mut self,
        seed_argb: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_inputs(window, cx);
        let syncable = self.store.read(cx).settings().syncable.clone();
        let mode =
            AppearanceMode::from_config_str(&syncable.theme_mode).unwrap_or(AppearanceMode::System);
        let system_dark = matches!(
            cx.window_appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let effective_seed = seed_argb.unwrap_or(DEFAULT_SEED_ARGB);

        apply_theme(
            build_material_theme(mode, Some(effective_seed), system_dark),
            cx,
        );

        if let Some(inputs) = &self.inputs {
            inputs.custom_seed_hex.update(cx, |state, cx| {
                state.set_value(format_hex_seed_color(effective_seed), window, cx)
            });
        }
        self.seed_hex_error = None;
        self.dirty.seed_hex = false;

        self.commands.set_theme_seed_color(seed_argb);
        self.commands
            .notify_info(rust_i18n::t!("settings.saved_toast").into_owned());
        cx.notify();
    }

    /// Validates the custom HEX seed color input, applies it live, and persists it.
    pub fn apply_custom_seed_hex(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.ensure_inputs(window, cx);
        let Some(inputs) = &self.inputs else {
            return false;
        };

        let raw = inputs.custom_seed_hex.read(cx).value();
        let Some(argb) = parse_hex_seed_color(raw.as_ref()) else {
            self.seed_hex_error =
                Some(rust_i18n::t!("settings.accent.custom_hex_invalid").into_owned());
            cx.notify();
            return false;
        };

        self.apply_seed_color(Some(argb), window, cx);
        true
    }

    pub(super) fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.store.read(cx).settings().clone();
        let draft = SettingsFormSnapshot::from_slice(&settings);
        let current_locale = rust_i18n::locale().to_string();

        if self.inputs.is_none() {
            let mixed_port = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.mixed_port.clone())
                    .placeholder(
                        rust_i18n::t!("settings.network.mixed_port_placeholder").into_owned(),
                    )
            });
            let bypass = cx.new(|cx| {
                TextAreaState::new(window, cx)
                    .auto_grow(2, 5)
                    .default_value(draft.bypass.clone())
                    .placeholder(rust_i18n::t!("settings.network.bypass_placeholder").into_owned())
            });
            let tun_mtu = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.tun_mtu.clone())
                    .placeholder(rust_i18n::t!("settings.tun.mtu_placeholder").into_owned())
            });
            let tun_dns_hijack = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.tun_dns_hijack.clone())
                    .placeholder(rust_i18n::t!("settings.tun.dns_hijack_placeholder").into_owned())
            });
            let tun_exclude_routes = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.tun_exclude_routes.clone())
                    .placeholder(
                        rust_i18n::t!("settings.tun.exclude_routes_placeholder").into_owned(),
                    )
            });
            let tun_interface = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.tun_interface.clone())
                    .placeholder(rust_i18n::t!("settings.machine.tun_auto").into_owned())
            });
            let custom_seed_hex = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.seed_hex.clone())
                    .placeholder(
                        rust_i18n::t!("settings.accent.custom_hex_placeholder").into_owned(),
                    )
            });
            let delay_test_url = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.delay_test_url.clone())
                    .placeholder(
                        rust_i18n::t!("settings.kernel.delay_url_placeholder").into_owned(),
                    )
            });
            let delay_test_timeout_ms = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.delay_test_timeout_ms.clone())
                    .placeholder(
                        rust_i18n::t!("settings.kernel.delay_timeout_placeholder").into_owned(),
                    )
            });
            let dns_fake_ip_range = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.dns_fake_ip_range.clone())
                    .placeholder(
                        rust_i18n::t!("settings.dns.fake_ip_range_placeholder").into_owned(),
                    )
            });
            let dns_fake_ip_filter = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.dns_fake_ip_filter.clone())
                    .placeholder(
                        rust_i18n::t!("settings.dns.fake_ip_filter_placeholder").into_owned(),
                    )
            });
            let dns_default_nameserver = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.dns_default_nameserver.clone())
                    .placeholder(rust_i18n::t!("settings.dns.default_ns_placeholder").into_owned())
            });
            let dns_nameserver = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.dns_nameserver.clone())
                    .placeholder(rust_i18n::t!("settings.dns.nameserver_placeholder").into_owned())
            });
            let dns_direct_nameserver = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.dns_direct_nameserver.clone())
                    .placeholder(rust_i18n::t!("settings.dns.direct_ns_placeholder").into_owned())
            });
            let dns_fallback = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.dns_fallback.clone())
                    .placeholder(rust_i18n::t!("settings.dns.fallback_placeholder").into_owned())
            });
            let dns_hosts = cx.new(|cx| {
                TextAreaState::new(window, cx)
                    .auto_grow(2, 5)
                    .default_value(draft.dns_hosts.clone())
                    .placeholder(rust_i18n::t!("settings.dns.hosts_placeholder").into_owned())
            });
            let local_backup_passphrase = cx.new(|cx| {
                TextFieldState::new(window, cx).masked(true).placeholder(
                    rust_i18n::t!("settings.maintenance.local_backup.passphrase_placeholder")
                        .into_owned(),
                )
            });
            let local_backup_path = cx.new(|cx| {
                TextFieldState::new(window, cx).placeholder(
                    rust_i18n::t!("settings.maintenance.local_backup.path_placeholder")
                        .into_owned(),
                )
            });
            let webdav_url = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.webdav_url.clone())
                    .placeholder(
                        rust_i18n::t!("settings.maintenance.webdav.url_placeholder").into_owned(),
                    )
            });
            let webdav_username = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.webdav_username.clone())
                    .placeholder(
                        rust_i18n::t!("settings.maintenance.webdav.username_placeholder")
                            .into_owned(),
                    )
            });
            let webdav_password = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .masked(true)
                    .default_value(draft.webdav_password.clone())
                    .placeholder(
                        rust_i18n::t!("settings.maintenance.webdav.password_placeholder")
                            .into_owned(),
                    )
            });
            let webdav_remote_dir = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.webdav_remote_dir.clone())
                    .placeholder(
                        rust_i18n::t!("settings.maintenance.webdav.remote_dir_placeholder")
                            .into_owned(),
                    )
            });
            let webdav_passphrase = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .masked(true)
                    .default_value(draft.webdav_passphrase.clone())
                    .placeholder(
                        rust_i18n::t!("settings.maintenance.webdav.passphrase_placeholder")
                            .into_owned(),
                    )
            });
            let webdav_interval_mins = cx.new(|cx| {
                TextFieldState::new(window, cx)
                    .default_value(draft.webdav_interval_mins.clone())
                    .placeholder(
                        rust_i18n::t!("settings.maintenance.webdav.interval_placeholder")
                            .into_owned(),
                    )
            });

            let subscriptions = vec![
                cx.subscribe(&mixed_port, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.mixed_port = true;
                        this.mixed_port_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(&bypass, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.bypass = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&tun_mtu, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.tun_mtu = true;
                        this.tun_mtu_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(&tun_dns_hijack, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.tun_dns_hijack = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&tun_exclude_routes, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.tun_exclude_routes = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&tun_interface, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.tun_interface = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&custom_seed_hex, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.seed_hex = true;
                        this.seed_hex_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(&delay_test_url, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.delay_test_url = true;
                        this.delay_url_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &delay_test_timeout_ms,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.dirty.delay_test_timeout_ms = true;
                            this.delay_timeout_error = None;
                            cx.notify();
                        }
                    },
                ),
                cx.subscribe(&dns_fake_ip_range, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.dns_fake_ip_range = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&dns_fake_ip_filter, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.dns_fake_ip_filter = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &dns_default_nameserver,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.dirty.dns_default_nameserver = true;
                            cx.notify();
                        }
                    },
                ),
                cx.subscribe(&dns_nameserver, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.dns_nameserver = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &dns_direct_nameserver,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.dirty.dns_direct_nameserver = true;
                            cx.notify();
                        }
                    },
                ),
                cx.subscribe(&dns_fallback, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.dns_fallback = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&dns_hosts, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.dns_hosts = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(
                    &local_backup_passphrase,
                    |this, _, ev: &TextFieldEvent, cx| {
                        if matches!(ev, TextFieldEvent::Change) {
                            this.local_backup_passphrase_error = None;
                            cx.notify();
                        }
                    },
                ),
                cx.subscribe(&local_backup_path, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.local_backup_path_error = None;
                        cx.notify();
                    }
                }),
                cx.subscribe(&webdav_url, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.webdav_url = true;
                        this.webdav_url_error = None;
                        this.webdav_test_state = WebDavTestState::Idle;
                        cx.notify();
                    }
                }),
                cx.subscribe(&webdav_username, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.webdav_username = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&webdav_password, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.webdav_password = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&webdav_remote_dir, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.webdav_remote_dir = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&webdav_passphrase, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.webdav_passphrase = true;
                        cx.notify();
                    }
                }),
                cx.subscribe(&webdav_interval_mins, |this, _, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Change) {
                        this.dirty.webdav_interval_mins = true;
                        this.webdav_interval_error = None;
                        cx.notify();
                    }
                }),
            ];

            self.inputs = Some(SettingsFormInputs {
                mixed_port,
                bypass,
                tun_mtu,
                tun_dns_hijack,
                tun_exclude_routes,
                tun_interface,
                custom_seed_hex,
                delay_test_url,
                delay_test_timeout_ms,
                dns_fake_ip_range,
                dns_fake_ip_filter,
                dns_default_nameserver,
                dns_nameserver,
                dns_direct_nameserver,
                dns_fallback,
                dns_hosts,
                local_backup_passphrase,
                local_backup_path,
                webdav_url,
                webdav_username,
                webdav_password,
                webdav_remote_dir,
                webdav_passphrase,
                webdav_interval_mins,
                _subscriptions: subscriptions,
            });
            self.synced_settings_revision = settings.revision;
            self.synced_locale = current_locale;
            return;
        }

        if let Some(inputs) = &self.inputs {
            if settings.revision != self.synced_settings_revision {
                sync_single_input(
                    &inputs.mixed_port,
                    self.dirty.mixed_port,
                    &draft.mixed_port,
                    window,
                    cx,
                );
                sync_multiline_input(&inputs.bypass, self.dirty.bypass, &draft.bypass, window, cx);
                sync_single_input(
                    &inputs.tun_mtu,
                    self.dirty.tun_mtu,
                    &draft.tun_mtu,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.tun_dns_hijack,
                    self.dirty.tun_dns_hijack,
                    &draft.tun_dns_hijack,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.tun_exclude_routes,
                    self.dirty.tun_exclude_routes,
                    &draft.tun_exclude_routes,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.tun_interface,
                    self.dirty.tun_interface,
                    &draft.tun_interface,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.custom_seed_hex,
                    self.dirty.seed_hex,
                    &draft.seed_hex,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.delay_test_url,
                    self.dirty.delay_test_url,
                    &draft.delay_test_url,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.delay_test_timeout_ms,
                    self.dirty.delay_test_timeout_ms,
                    &draft.delay_test_timeout_ms,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.dns_fake_ip_range,
                    self.dirty.dns_fake_ip_range,
                    &draft.dns_fake_ip_range,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.dns_fake_ip_filter,
                    self.dirty.dns_fake_ip_filter,
                    &draft.dns_fake_ip_filter,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.dns_default_nameserver,
                    self.dirty.dns_default_nameserver,
                    &draft.dns_default_nameserver,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.dns_nameserver,
                    self.dirty.dns_nameserver,
                    &draft.dns_nameserver,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.dns_direct_nameserver,
                    self.dirty.dns_direct_nameserver,
                    &draft.dns_direct_nameserver,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.dns_fallback,
                    self.dirty.dns_fallback,
                    &draft.dns_fallback,
                    window,
                    cx,
                );
                sync_multiline_input(
                    &inputs.dns_hosts,
                    self.dirty.dns_hosts,
                    &draft.dns_hosts,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.webdav_url,
                    self.dirty.webdav_url,
                    &draft.webdav_url,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.webdav_username,
                    self.dirty.webdav_username,
                    &draft.webdav_username,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.webdav_password,
                    self.dirty.webdav_password,
                    &draft.webdav_password,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.webdav_remote_dir,
                    self.dirty.webdav_remote_dir,
                    &draft.webdav_remote_dir,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.webdav_passphrase,
                    self.dirty.webdav_passphrase,
                    &draft.webdav_passphrase,
                    window,
                    cx,
                );
                sync_single_input(
                    &inputs.webdav_interval_mins,
                    self.dirty.webdav_interval_mins,
                    &draft.webdav_interval_mins,
                    window,
                    cx,
                );
                self.synced_settings_revision = settings.revision;
            }

            if current_locale != self.synced_locale {
                inputs.tun_interface.update(cx, |state, cx| {
                    state.set_placeholder(
                        rust_i18n::t!("settings.machine.tun_auto").into_owned(),
                        window,
                        cx,
                    );
                });
                self.synced_locale = current_locale;
            }
        }
    }

    fn render_category_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let weak = cx.weak_entity();
        let items: Vec<NavigationItem> = SettingsCategory::ALL
            .iter()
            .map(|&category| {
                NavigationItem::new(category.id_str(), category.localized_label())
                    .icon(symbol_icon(category.symbol()).size(px(20.0)))
                    .indicator_padding(LogicalEdges::ZERO, LogicalEdges::symmetric(12.0, 0.0))
            })
            .collect();

        let nav_items = NavigationItems::new(
            "settings-category-nav",
            rust_i18n::t!("settings.category_nav_label").into_owned(),
            items,
        )
        .selected(self.active_category.id_str())
        .on_select(move |id, _, cx| {
            if let Some(category) = SettingsCategory::from_id_str(id.as_ref()) {
                let _ = weak.update(cx, |this, cx| {
                    this.select_category(category, cx);
                });
            }
        });

        div()
            .id("settings-category-rail")
            .h_full()
            .flex_none()
            .border_r_1()
            .border_color(tokens.outline_variant)
            .child(
                NavigationRail::new("settings-category-rail-inner", nav_items)
                    .mode(RailMode::Expanded)
                    .expanded_width(px(220.0))
                    .content_padding(LogicalEdges::new(16.0, 8.0, 16.0, 8.0))
                    .header_spacing(px(10.0))
                    .title(rust_i18n::t!("settings.title").into_owned())
                    .colors(NavigationRailColors {
                        container: Some(tokens.surface),
                        ..Default::default()
                    })
                    .shapes(NavigationRailShapes {
                        expanded: Some(CornerShape::Radii([0.0; 4])),
                        ..Default::default()
                    }),
            )
    }

    fn render_narrow_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let weak = cx.weak_entity();
        let active_id = self.active_category.id_str();

        let tabs = ButtonGroup::connected(
            "settings-category-tabs",
            rust_i18n::t!("settings.category_nav_label").into_owned(),
            SettingsCategory::ALL
                .iter()
                .map(|cat| ButtonGroupItem::new(cat.id_str(), cat.localized_label()))
                .collect::<Vec<_>>(),
        )
        .selection(ButtonGroupSelection::SingleRequired, [active_id.into()])
        .on_change(move |selected, _, cx| {
            if let Some(first) = selected.first()
                && let Some(category) = SettingsCategory::from_id_str(first.as_ref())
            {
                let _ = weak.update(cx, |this, cx| {
                    this.select_category(category, cx);
                });
            }
        });

        div()
            .id("settings-narrow-header")
            .w_full()
            .px(px(16.0))
            .pt(px(16.0))
            .pb(px(12.0))
            .border_b_1()
            .border_color(tokens.outline_variant)
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tokens.on_surface)
                    .child(rust_i18n::t!("settings.title").into_owned()),
            )
            .child(tabs)
    }
}

fn sync_single_input(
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

fn sync_multiline_input(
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

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_inputs(window, cx);

        let viewport_width = f32::from(window.viewport_size().width);
        let is_narrow = viewport_width < NARROW_VIEWPORT_BREAKPOINT_PX;

        let form_body = match self.active_category {
            SettingsCategory::Network => self.render_network_category(cx).into_any_element(),
            SettingsCategory::Kernel => self.render_kernel_category(cx).into_any_element(),
            SettingsCategory::General => self.render_general_category(cx).into_any_element(),
            SettingsCategory::Maintenance => {
                self.render_maintenance_category(cx).into_any_element()
            }
        };

        let content_pane = div()
            .id("settings-content-pane")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(if is_narrow { 16.0 } else { 20.0 }))
            .child(
                div()
                    .w_full()
                    .max_w(px(860.0))
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    .child(form_body),
            );

        if is_narrow {
            div()
                .id("settings-page")
                .size_full()
                .flex()
                .flex_col()
                .child(self.render_narrow_header(cx))
                .child(content_pane)
        } else {
            div()
                .id("settings-page")
                .size_full()
                .flex()
                .flex_row()
                .child(self.render_category_rail(cx))
                .child(content_pane)
        }
    }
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
