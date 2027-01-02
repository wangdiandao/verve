//! Palette groups and dispatch to shell actions or the command bridge.

use super::actions::copy_terminal_proxy;
use super::{AppShell, TITLE_BAR_HEIGHT_PX};
use crate::features::settings::{Field as SettingsField, SettingsTarget};
use crate::shell::nav::{RouteId, route_registry};
use gpui::{AnyElement, Context, Entity, IntoElement, Window, px};
use gpui_material::{CommandGroup, CommandItem, CommandPalette, CommandPaletteState, IconName};
use verve_core::RuntimeSlice;
use verve_core::kernel::ProxyMode;
use verve_ui_kit::ThemeTokens;

fn navigation_group() -> CommandGroup {
    let mod_prefix = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    };

    let commands = route_registry().iter().enumerate().map(|(index, entry)| {
        let (label, icon, keywords): (_, _, &[&str]) = match entry.route {
            RouteId::Overview => (
                "command_palette.items.go_overview",
                IconName::ArrowForward,
                &["overview", "home", "dashboard", "概览"],
            ),
            RouteId::Proxies => (
                "command_palette.items.go_proxies",
                IconName::ArrowForward,
                &["proxies", "nodes", "latency", "代理", "节点"],
            ),
            RouteId::Profiles => (
                "command_palette.items.go_profiles",
                IconName::Description,
                &["profiles", "subscriptions", "yaml", "配置", "订阅"],
            ),
            RouteId::Activity => (
                "command_palette.items.go_activity",
                IconName::ArrowForward,
                &[
                    "activity",
                    "connections",
                    "rules",
                    "logs",
                    "活动",
                    "连接",
                    "规则",
                    "日志",
                ],
            ),
            RouteId::Settings => (
                "command_palette.items.go_settings",
                IconName::ArrowForward,
                &["settings", "preferences", "dns", "tun", "设置"],
            ),
        };
        CommandItem::new(
            format!("nav:{}", entry.id),
            rust_i18n::t!(label).into_owned(),
        )
        .icon(icon)
        .shortcut(format!("{mod_prefix}{}", index + 1))
        .keywords(keywords.iter().copied())
    });
    CommandGroup::new(
        rust_i18n::t!("command_palette.groups.navigation").into_owned(),
        commands,
    )
}

fn routing_group(runtime: &RuntimeSlice) -> CommandGroup {
    let sysproxy_enabled = runtime.system_proxy_enabled;
    let tun_enabled = runtime.tun_enabled;
    let mode_icon = |mode: ProxyMode| {
        if runtime.proxy_mode == mode {
            IconName::Check
        } else {
            IconName::ChevronRight
        }
    };

    let sysproxy_label = if sysproxy_enabled {
        rust_i18n::t!("command_palette.items.disable_system_proxy").into_owned()
    } else {
        rust_i18n::t!("command_palette.items.enable_system_proxy").into_owned()
    };
    let tun_label = if tun_enabled {
        rust_i18n::t!("command_palette.items.disable_tun").into_owned()
    } else {
        rust_i18n::t!("command_palette.items.enable_tun").into_owned()
    };

    CommandGroup::new(
        rust_i18n::t!("command_palette.groups.routing").into_owned(),
        [
            CommandItem::new(
                "mode:rule",
                rust_i18n::t!("command_palette.items.mode_rule").into_owned(),
            )
            .icon(mode_icon(ProxyMode::Rule))
            .keywords(["rule", "mode", "routing", "规则"]),
            CommandItem::new(
                "mode:global",
                rust_i18n::t!("command_palette.items.mode_global").into_owned(),
            )
            .icon(mode_icon(ProxyMode::Global))
            .keywords(["global", "mode", "routing", "全局"]),
            CommandItem::new(
                "mode:direct",
                rust_i18n::t!("command_palette.items.mode_direct").into_owned(),
            )
            .icon(mode_icon(ProxyMode::Direct))
            .keywords(["direct", "mode", "routing", "直连"]),
            CommandItem::new("network:toggle-sysproxy", sysproxy_label)
                .icon(if sysproxy_enabled {
                    IconName::Check
                } else {
                    IconName::MotionPhotosOn
                })
                .keywords(["system proxy", "sysproxy", "proxy", "系统代理"]),
            CommandItem::new("network:toggle-tun", tun_label)
                .icon(if tun_enabled {
                    IconName::Check
                } else {
                    IconName::Contrast
                })
                .keywords(["tun", "vpn", "virtual nic", "虚拟网卡"]),
            CommandItem::new(
                "network:copy-terminal-proxy",
                rust_i18n::t!("command_palette.items.copy_terminal_proxy").into_owned(),
            )
            .icon(IconName::Edit)
            .keywords([
                "terminal",
                "shell",
                "export",
                "env",
                "http_proxy",
                "终端",
                "代理命令",
            ]),
        ],
    )
}

fn actions_group(kernel_running: bool, tokens: &ThemeTokens) -> CommandGroup {
    let kernel_toggle_label = if kernel_running {
        rust_i18n::t!("command_palette.items.stop_kernel").into_owned()
    } else {
        rust_i18n::t!("command_palette.items.start_kernel").into_owned()
    };
    let theme_label = if tokens.is_dark {
        rust_i18n::t!("command_palette.items.toggle_theme_light").into_owned()
    } else {
        rust_i18n::t!("command_palette.items.toggle_theme_dark").into_owned()
    };
    let theme_icon = if tokens.is_dark {
        IconName::LightMode
    } else {
        IconName::DarkMode
    };

    CommandGroup::new(
        rust_i18n::t!("command_palette.groups.actions").into_owned(),
        [
            CommandItem::new("kernel:toggle", kernel_toggle_label)
                .icon(if kernel_running {
                    IconName::Close
                } else {
                    IconName::MotionPhotosOn
                })
                .keywords(["kernel", "mihomo", "start", "stop", "内核", "启动", "停止"]),
            CommandItem::new(
                "kernel:restart",
                rust_i18n::t!("command_palette.items.restart_kernel").into_owned(),
            )
            .icon(IconName::MotionPhotosOn)
            .keywords(["kernel", "mihomo", "restart", "reload", "内核", "重启"]),
            CommandItem::new("theme:toggle", theme_label)
                .icon(theme_icon)
                .keywords([
                    "theme",
                    "dark",
                    "light",
                    "appearance",
                    "主题",
                    "深色",
                    "浅色",
                ]),
            CommandItem::new(
                "profiles:import-url",
                rust_i18n::t!("overview.profile_card.import_subscription").into_owned(),
            )
            .icon(IconName::Edit)
            .keywords(["import subscription", "url", "导入订阅"]),
            CommandItem::new(
                "profiles:import-local",
                rust_i18n::t!("profiles.new_local_btn").into_owned(),
            )
            .icon(IconName::Archive)
            .keywords([
                "import local",
                "New / Import Local",
                "新建 / 导入本地",
                "yaml",
                "本地配置",
                "导入文件",
            ]),
            CommandItem::new(
                "profiles:refresh-all",
                rust_i18n::t!("command_palette.items.refresh_all_profiles").into_owned(),
            )
            .icon(IconName::Archive)
            .keywords([
                "profiles",
                "subscriptions",
                "refresh",
                "update",
                "订阅",
                "更新",
                "刷新",
            ]),
        ],
    )
}

impl AppShell {
    /// Returns the shell's [`CommandPaletteState`] entity.
    pub fn command_palette(&self) -> &Entity<CommandPaletteState> {
        &self.command_palette
    }

    /// Opens the shell command palette and focuses its search input.
    pub fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.command_palette
            .update(cx, |palette, cx| palette.open(window, cx));
    }

    /// Toggles the shell command palette open or closed (`Ctrl+K` / `Cmd+K`).
    pub fn toggle_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.command_palette
            .update(cx, |palette, cx| palette.toggle(window, cx));
    }

    pub(super) fn render_command_palette(
        &self,
        runtime: &RuntimeSlice,
        tokens: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sysproxy_enabled = runtime.system_proxy_enabled;
        let tun_enabled = runtime.tun_enabled;
        let mixed_port = runtime.mixed_port;
        let kernel_running = runtime.kernel_running;
        let store_palette = self.store.clone();
        let next_theme_mode = if tokens.is_dark { "light" } else { "dark" };
        let weak_shell = cx.weak_entity();
        let commands = self.commands.clone();
        let scrim_opacity = if tokens.is_dark { 0.52 } else { 0.28 };

        let mut groups = vec![
            navigation_group(),
            routing_group(runtime),
            actions_group(kernel_running, tokens),
        ];
        if self.command_palette.read(cx).is_open(cx) {
            let index = if self.active_route() == RouteId::Settings {
                0
            } else {
                groups.len()
            };
            groups.insert(index, SettingsField::commands());
        }

        CommandPalette::grouped("verve-command-palette", &self.command_palette, groups)
            .accessible_label(rust_i18n::t!("command_palette.accessible_label").into_owned())
            .placeholder(rust_i18n::t!("command_palette.placeholder").into_owned())
            .empty_label(rust_i18n::t!("command_palette.empty").into_owned())
            .clear_label(rust_i18n::t!("material.clear").into_owned())
            .close_label(rust_i18n::t!("shell.window.close").into_owned())
            .scrim_top_inset(px(TITLE_BAR_HEIGHT_PX))
            .layer(1)
            .scrim_opacity(scrim_opacity)
            .on_select(move |item, window, cx| match item.id().as_ref() {
                id if id.starts_with("settings:") => {
                    if let Some(field) = SettingsField::from_command(id) {
                        let _ = weak_shell.update(cx, |shell, cx| {
                            shell.navigate_settings(SettingsTarget::Field(field), window, cx)
                        });
                    }
                }

                id if id.starts_with("nav:") => {
                    if let Some(route) = id.strip_prefix("nav:").and_then(RouteId::from_id_str) {
                        let _ =
                            weak_shell.update(cx, |shell, cx| shell.navigate(route, window, cx));
                    }
                }
                "mode:rule" => commands.set_proxy_mode(ProxyMode::Rule),
                "mode:global" => commands.set_proxy_mode(ProxyMode::Global),
                "mode:direct" => commands.set_proxy_mode(ProxyMode::Direct),
                "network:toggle-sysproxy" => commands.set_system_proxy(!sysproxy_enabled),
                "network:toggle-tun" => {
                    let _ = weak_shell.update(cx, |shell, cx| {
                        shell.toggle_tun_from_shell(!tun_enabled, window, cx);
                    });
                }

                "network:copy-terminal-proxy" => {
                    copy_terminal_proxy(&store_palette, &commands, mixed_port, cx)
                }
                "kernel:toggle" => {
                    if kernel_running {
                        commands.stop_kernel();
                    } else {
                        commands.start_kernel();
                    }
                }
                "kernel:restart" => commands.restart_kernel(),
                "theme:toggle" => commands.set_theme_mode(next_theme_mode),
                id @ ("profiles:import-url" | "profiles:import-local") => {
                    let _ = weak_shell.update(cx, |shell, cx| {
                        shell.open_profile_import(id == "profiles:import-local", window, cx);
                    });
                }
                "profiles:refresh-all" => commands.refresh_all_profiles(),
                _ => {}
            })
            .into_any_element()
    }
}

#[test]
fn every_navigation_command_resolves_to_its_registered_tab() {
    let group = navigation_group();
    assert_eq!(group.items().len(), route_registry().len());
    for (item, entry) in group.items().iter().zip(route_registry()) {
        let id = item.id().strip_prefix("nav:").unwrap();
        assert_eq!(RouteId::from_id_str(id), Some(entry.route));
    }
}
