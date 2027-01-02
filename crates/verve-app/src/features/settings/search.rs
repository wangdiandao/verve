//! Searchable settings destinations shared by the command palette and the settings form.
use super::{SettingsCategory, SettingsView};
use gpui::{
    AnyElement, Context, FocusHandle, InteractiveElement, IntoElement, ParentElement, ScrollAnchor,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_material::{ChoiceTile, CommandGroup, CommandItem, IconName, SwitchTile};
use gpui_material_symbols::Symbol;
use rust_i18n::t;
use std::cell::Cell;

macro_rules! fields {
    ($($field:ident, $category:ident, $key:literal, [$($alias:literal),*];)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Field { $($field,)* }

        impl Field {
            pub(crate) fn from_command(id: &str) -> Option<Self> {
                match id {
                    $(concat!("settings:", $key) => Some(Self::$field),)*
                    _ => None,
                }
            }

            pub(crate) fn category(self) -> SettingsCategory {
                match self {
                    $(Self::$field => SettingsCategory::$category,)*
                }
            }

            pub(crate) fn commands() -> CommandGroup {
                CommandGroup::new(t!("nav.settings").into_owned(), [
                    $(CommandItem::new(concat!("settings:", $key), format!("{} · {}", SettingsCategory::$category.localized_label(), t!($key)))
                        .icon(IconName::ArrowForward)
                        .keywords([t!($key, locale = "zh-CN").into_owned(), t!($key, locale = "en-US").into_owned(), $($alias.to_owned()),*]),)*
                ])
            }
        }
    };
}

fields! {
    Hotkeys, General, "settings.hotkeys.enabled", ["hotkey", "快捷键"];
    AllowLan, Network, "settings.network.allow_lan", ["allow-lan", "局域网"];
    Ipv6, Network, "settings.network.ipv6", ["ipv6"];
    DefaultBypass, Network, "settings.network.use_default_bypass", ["默认绕过"];
    AutoRoute, Network, "settings.tun.auto_route", ["auto-route"];
    StrictRoute, Network, "settings.tun.strict_route", ["strict-route"];
    AutoDisableProxy, Network, "settings.tun.auto_disable_sysproxy", ["自动关闭系统代理"];
    ServiceMode, Network, "settings.machine.service_mode", ["service", "服务模式"];
    LogLevel, Kernel, "settings.kernel.log_level_label", ["log-level"];
    UnifiedDelay, Kernel, "settings.kernel.unified_delay", ["unified-delay"];
    TcpConcurrent, Kernel, "settings.kernel.tcp_concurrent", ["tcp-concurrent"];
    Sniffer, Kernel, "settings.kernel.sniffer_mode_label", ["sniffer"];
    FindProcess, Kernel, "settings.kernel.find_process_mode_label", ["find-process-mode"];
    AutoClose, Kernel, "settings.kernel.auto_close_connections", ["自动断开"];
    RespectRules, Kernel, "settings.dns.respect_rules", ["respect-rules"];
    GeoUpdate, Kernel, "settings.kernel.geo_auto_update_label", ["geo-auto-update"];
    Panel, Kernel, "settings.panel.title", ["dashboard", "yacd", "metacubexd", "控制面板"];
    Controller, Kernel, "settings.external_controller.enabled", ["external-controller"];
    CorsPrivate, Kernel, "settings.external_controller.cors_private_network", ["allow-private-network"];
    AutoLaunch, General, "settings.machine.auto_launch", ["开机启动", "autostart"];
    SilentStart, General, "settings.machine.silent_start", ["托盘", "静默"];
    ConfirmExit, General, "settings.machine.confirm_on_exit", ["退出"];
    Retention, Maintenance, "settings.maintenance.logs_dirs.retention_label", ["retention", "days"];
    AutoUpdate, Maintenance, "settings.maintenance.about.auto_check_updates", ["更新检测"];
    MixedPort, Network, "common.mixed_port", ["mixed-port", "入站端口"];
    Bypass, Network, "settings.network.bypass", ["no_proxy", "白名单"];
    Uwp, Network, "settings.network.uwp.title", ["AppContainer", "回环", "loopback"];
    ProxyTarget, Network, "settings.network.proxy_mode", ["PAC","固定代理","脚本地址"];
    Guard, Network, "settings.network.sysproxy_guard", ["sysproxy", "守护"];
    GuardInterval, Network, "settings.network.sysproxy_guard_interval", ["guard", "interval"];
    Stack, Network, "settings.tun.stack_label", ["tun", "gvisor"];
    Mtu, Network, "settings.tun.mtu_label", ["tun", "mtu"];
    TunInterface, Network, "settings.tun.interface_label", ["tun", "网卡"];
    DnsHijack, Network, "settings.tun.dns_hijack_label", ["tun", "dns-hijack"];
    ExcludeRoutes, Network, "settings.tun.exclude_routes_label", ["route-exclude-address"];
    ExcludeInterface, Network, "settings.tun.exclude_interface_label", ["exclude-interface"];
    IncludeInterface, Network, "settings.tun.include_interface_label", ["include-interface"];
    KernelPath, Kernel, "settings.kernel.binary_path_label", ["mihomo.exe", "内核路径", "兼容性", "compatibility", "capabilities"];
    DelayUrl, Kernel, "settings.kernel.delay_url_label", ["url-test", "测速地址"];
    DelayTimeout, Kernel, "settings.kernel.delay_timeout_label", ["delay", "timeout", "测速超时"];
    DnsQuery, Kernel, "settings.dns.query.open_btn", ["nslookup"];
    DnsYaml, Kernel, "settings.dns.edit_yaml_btn", ["dns", "yaml"];
    Dns, Kernel, "settings.dns.enabled", ["dns", "覆写"];
    DnsMode, Kernel, "settings.dns.mode_label", ["dns", "mode"];
    EnhancedMode, Kernel, "settings.dns.enhanced_mode_label", ["enhanced-mode"];
    FakeIpRange, Kernel, "settings.dns.fake_ip_range_label", ["fake-ip-range"];
    FakeIpFilter, Kernel, "settings.dns.fake_ip_filter_label", ["fake-ip-filter"];
    DefaultNs, Kernel, "settings.dns.default_ns_label", ["default-nameserver"];
    Nameserver, Kernel, "settings.dns.nameserver_label", ["nameserver"];
    DirectNs, Kernel, "settings.dns.direct_ns_label", ["direct-nameserver"];
    Fallback, Kernel, "settings.dns.fallback_label", ["fallback"];
    Hosts, Kernel, "settings.dns.hosts_label", ["hosts"];
    GeoData, Kernel, "settings.kernel.update_geodata", ["geoip", "geosite"];
    ActiveYaml, Kernel, "settings.kernel.preview_active_yaml", ["运行配置"];
    ControllerAddress, Kernel, "settings.external_controller.listen_addr_label", ["external-controller", "外部控制器"];
    ControllerSecret, Kernel, "settings.external_controller.secret_label", ["api", "secret"];
    Cors, Kernel, "settings.external_controller.cors_origins_label", ["cors", "跨域"];
    Theme, General, "settings.appearance.theme_mode", ["深色", "light", "dark"];
    Accent, General, "settings.accent.label", ["强调色","配色","accent","hex"];
    ResetAppearance, General, "settings.appearance.reset", ["重置外观", "reset appearance"];
    Contrast, General, "settings.appearance.contrast", ["高对比度", "high contrast", "可读性", "readability"];
    Density, General, "settings.appearance.ui_density", ["紧凑", "compact"];
    Language, General, "settings.general.language", ["locale", "中文", "english"];
    Backup, Maintenance, "settings.maintenance.local_backup.title", ["备份", "restore", "还原"];
    WebDav, Maintenance, "settings.maintenance.webdav.title", ["webdav", "云同步"];
    SafetySnapshots, Maintenance, "settings.maintenance.safety_snapshots.title", ["安全快照", "undo"];
    NetworkCheck, Maintenance, "settings.maintenance.network_check.title", ["系统路径", "system route", "http", "tls", "tcp", "网络检测", "专项", "GitHub", "YouTube", "Netflix", "ChatGPT"];
    Diagnostics, Maintenance, "settings.maintenance.diagnostics.title", ["diagnostics", "排障"];
}

#[derive(Clone, Copy)]
pub(crate) enum SettingsTarget {
    Category(SettingsCategory),
    Field(Field),
}

impl SettingsTarget {
    pub(crate) fn category(self) -> SettingsCategory {
        match self {
            Self::Category(category) => category,
            Self::Field(field) => field.category(),
        }
    }
}

pub(super) struct Destination {
    field: Field,
    anchor: ScrollAnchor,
    focus: FocusHandle,
    pending: bool,
    group: Cell<bool>,
}

impl SettingsView {
    pub(crate) fn reveal(&mut self, target: SettingsTarget, cx: &mut Context<Self>) {
        let SettingsTarget::Field(field) = target else {
            self.select_category(target.category(), cx);
            return;
        };
        use Field::*;
        let settings = &self.store.read(cx).settings().syncable;
        let dns = &settings.dns;
        let field = match field {
            DefaultBypass | Bypass
                if self
                    .store
                    .read(cx)
                    .settings()
                    .local
                    .system_proxy_pac_url
                    .is_some() =>
            {
                ProxyTarget
            }
            GuardInterval if !settings.sysproxy_guard_enabled => Guard,
            RespectRules | DnsMode | EnhancedMode | FakeIpRange | FakeIpFilter | DefaultNs
            | Nameserver | DirectNs | Fallback | Hosts => {
                if !dns.enabled {
                    Dns
                } else if dns.mode.eq_ignore_ascii_case("yaml") {
                    DnsMode
                } else if matches!(field, FakeIpRange | FakeIpFilter)
                    && dns.enhanced_mode.eq_ignore_ascii_case("redir-host")
                {
                    EnhancedMode
                } else {
                    field
                }
            }
            Panel | Controller | CorsPrivate | ControllerAddress | ControllerSecret | Cors => {
                self.kernel.external_controller_expanded = true;
                field
            }
            _ => field,
        };
        self.select_category(field.category(), cx);
        self.destination = Some(Destination {
            field,
            anchor: ScrollAnchor::for_handle(self.scroll.clone()),
            focus: cx.focus_handle(),
            pending: true,
            group: Cell::new(false),
        });
        cx.notify();
    }

    pub(super) fn finish_navigation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.destination.as_mut().filter(|d| d.pending) else {
            return;
        };
        target.pending = false;
        let group = target.group.get();
        target.anchor.scroll_to(window, cx);
        let focus = target.focus.clone();
        // The target page may be mounting. Wait until its tab groups are in the focus tree.
        let weak = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let _ = weak.update(cx, |view, cx| {
                if view.destination.as_ref().is_some_and(|d| d.focus == focus) {
                    window.focus(&focus, cx);
                    if group {
                        window.focus_next(cx);
                    }
                    cx.notify();
                }
            });
        });
    }

    fn marker(target: &Destination) -> impl IntoElement {
        div()
            .relative()
            .child(
                div()
                    .absolute()
                    .top(px(-24.))
                    .id("settings-search-target")
                    .anchor_scroll(Some(target.anchor.clone())),
            )
            .child(super::symbol_icon(Symbol::SEARCH))
    }

    pub(super) fn target_switch(&self, field: Field, tile: SwitchTile) -> SwitchTile {
        if let Some(target) = self.destination.as_ref().filter(|d| d.field == field) {
            tile.track_focus(&target.focus)
                .leading(Self::marker(target))
        } else {
            tile
        }
    }

    pub(super) fn target_choice(&self, field: Field, tile: ChoiceTile) -> ChoiceTile {
        if let Some(target) = self.destination.as_ref().filter(|d| d.field == field) {
            tile.track_focus(&target.focus)
                .leading(Self::marker(target))
        } else {
            tile
        }
    }

    pub(super) fn target(&self, field: Field, control: impl IntoElement) -> AnyElement {
        if let Some(target) = self.destination.as_ref().filter(|d| d.field == field) {
            target.group.set(true);
            div()
                .id("settings-search-target")
                .anchor_scroll(Some(target.anchor.clone()))
                .track_focus(&target.focus)
                .tab_group()
                .child(control)
                .into_any_element()
        } else {
            control.into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_setting_has_a_distinct_id_and_bilingual_search_terms() {
        let mut ids = HashSet::new();
        let group = Field::commands();
        assert!(!group.items().is_empty());
        for item in group.items() {
            let id = item.id().as_ref();
            assert!(ids.insert(id));
            assert!(Field::from_command(id).is_some());
            for name in &item.keywords_slice()[..2] {
                assert!(!name.is_empty());
                assert_ne!(name.as_ref(), id.trim_start_matches("settings:"));
                assert!(!name.contains("%{"));
            }
        }
        assert!(Field::from_command("nav:settings").is_none());
    }
}
