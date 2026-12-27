//! Linux `StatusNotifierItem` (`ksni`) tray adapter running over session D-Bus without GTK.

#[cfg(target_os = "linux")]
use std::thread::JoinHandle;

#[cfg(target_os = "linux")]
use ksni::TrayMethods;
#[cfg(target_os = "linux")]
use tokio::sync::mpsc;

#[cfg(target_os = "linux")]
use crate::SysError;
#[cfg(target_os = "linux")]
use crate::tray::{
    LeftClickDebouncer, MAX_TRAY_GROUPS, MAX_TRAY_NODES_SINGLE_GROUP, MAX_TRAY_PROFILES,
    TRAY_LEFT_CLICK_DEBOUNCE, TrayAction, TrayBackend, TrayDynamicMenu, TrayMenuState,
    TrayOutboundGroup, TrayRichAction, adaptive_tray_nodes_per_group, bounded_tray_indices,
    render_tray_icon_rgba,
};

#[cfg(target_os = "linux")]
const ICON_SIZE: u32 = 32;

#[cfg(target_os = "linux")]
enum WorkerCmd {
    Update(Box<TrayMenuState>),
    UpdateDynamic(Box<TrayDynamicMenu>),
    UpdateTooltipDetail(String),
    Shutdown,
}

#[cfg(target_os = "linux")]
struct KsniState {
    state: TrayMenuState,
    dynamic: TrayDynamicMenu,
    tooltip_detail: String,
    click_debouncer: LeftClickDebouncer,
    action_tx: mpsc::UnboundedSender<TrayAction>,
    rich_tx: Option<mpsc::UnboundedSender<TrayRichAction>>,
}

#[cfg(target_os = "linux")]
impl KsniState {
    fn mode_index(&self) -> usize {
        if self.state.proxy_mode.eq_ignore_ascii_case("global") {
            1
        } else if self.state.proxy_mode.eq_ignore_ascii_case("direct") {
            2
        } else {
            0
        }
    }

    fn send_basic(&self, action: TrayAction) {
        let _ = self.action_tx.send(action.clone());
        if let Some(rich_tx) = self.rich_tx.as_ref() {
            let _ = rich_tx.send(TrayRichAction::Basic(action));
        }
    }

    fn send_rich(&self, action: TrayRichAction) {
        if let Some(rich_tx) = self.rich_tx.as_ref() {
            let _ = rich_tx.send(action);
        }
    }
}

#[cfg(target_os = "linux")]
impl ksni::Tray for KsniState {
    fn id(&self) -> String {
        "verve".into()
    }

    fn title(&self) -> String {
        "Verve".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        let mut data = render_tray_icon_rgba(self.state.icon_state(), ICON_SIZE);
        for chunk in data.as_chunks_mut::<4>().0 {
            chunk.rotate_right(1);
        }
        vec![ksni::Icon {
            width: ICON_SIZE as i32,
            height: ICON_SIZE as i32,
            data,
        }]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let description = if self.tooltip_detail.is_empty() {
            self.state.active_mode_label().to_owned()
        } else {
            format!(
                "{}\n{}",
                self.state.active_mode_label(),
                self.tooltip_detail
            )
        };
        ksni::ToolTip {
            title: "Verve".into(),
            description,
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32, _token: Option<String>) {
        if self.click_debouncer.allow_now() {
            self.send_basic(TrayAction::ToggleWindow);
        }
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;

        let is_visible = self.state.window_visible;
        let mut items: Vec<ksni::MenuItem<Self>> = vec![
            StandardItem {
                label: if is_visible {
                    self.state.labels.hide_window.clone()
                } else {
                    self.state.labels.show_window.clone()
                },
                activate: Box::new(move |this: &mut Self, _token| {
                    this.send_basic(if is_visible {
                        TrayAction::HideWindow
                    } else {
                        TrayAction::ShowWindow
                    });
                }),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            RadioGroup {
                selected: self.mode_index(),
                select: Box::new(|this: &mut Self, idx, _token| {
                    let mode = match idx {
                        1 => "global",
                        2 => "direct",
                        _ => "rule",
                    };
                    this.send_basic(TrayAction::SetProxyMode(mode.to_owned()));
                }),
                options: vec![
                    RadioItem {
                        label: self.state.labels.mode_rule.clone(),
                        ..Default::default()
                    },
                    RadioItem {
                        label: self.state.labels.mode_global.clone(),
                        ..Default::default()
                    },
                    RadioItem {
                        label: self.state.labels.mode_direct.clone(),
                        ..Default::default()
                    },
                ],
            }
            .into(),
            ksni::MenuItem::Separator,
            CheckmarkItem {
                label: self.state.labels.system_proxy.clone(),
                checked: self.state.system_proxy_enabled,
                activate: Box::new(|this: &mut Self, _token| {
                    this.send_basic(TrayAction::ToggleSystemProxy);
                }),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: self.state.labels.tun_mode.clone(),
                checked: self.state.tun_enabled,
                activate: Box::new(|this: &mut Self, _token| {
                    this.send_basic(TrayAction::ToggleTun);
                }),
                ..Default::default()
            }
            .into(),
        ];

        let non_empty_groups: Vec<&TrayOutboundGroup> = self
            .dynamic
            .outbound_groups
            .iter()
            .filter(|g| !g.nodes.is_empty())
            .collect();
        let has_dynamic = !self.dynamic.profiles.is_empty()
            || !non_empty_groups.is_empty()
            || self.dynamic.show_copy_terminal_proxy
            || self.dynamic.show_restart_kernel
            || !self.dynamic.more.is_empty();
        if has_dynamic {
            items.push(ksni::MenuItem::Separator);
        }

        let mut reserved_items = usize::from(self.dynamic.show_copy_terminal_proxy)
            + usize::from(self.dynamic.show_restart_kernel)
            + if self.dynamic.more.is_empty() {
                0
            } else {
                1 + self.dynamic.more.len()
            };

        if !self.dynamic.profiles.is_empty() {
            let (indices, local_omitted) =
                bounded_tray_indices(&self.dynamic.profiles, MAX_TRAY_PROFILES, |p| p.active);
            let total_omitted = self.dynamic.omitted_profiles.saturating_add(local_omitted);
            reserved_items += 1 + indices.len() + usize::from(total_omitted > 0);
            let mut submenu: Vec<ksni::MenuItem<Self>> = indices
                .into_iter()
                .map(|idx| {
                    let profile = &self.dynamic.profiles[idx];
                    let id = profile.id.clone();
                    CheckmarkItem {
                        label: profile.name.clone(),
                        checked: profile.active,
                        activate: Box::new(move |this: &mut Self, _token| {
                            this.send_rich(TrayRichAction::SelectProfile(id.clone()));
                        }),
                        ..Default::default()
                    }
                    .into()
                })
                .collect();
            if total_omitted > 0 {
                submenu.push(
                    StandardItem {
                        label: self.dynamic.format_omitted_label(total_omitted),
                        enabled: false,
                        ..Default::default()
                    }
                    .into(),
                );
            }
            items.push(
                Submenu {
                    label: self.dynamic.profiles_label.clone(),
                    submenu,
                    ..Default::default()
                }
                .into(),
            );
        }

        if !non_empty_groups.is_empty() {
            let visible_groups = &non_empty_groups[..non_empty_groups.len().min(MAX_TRAY_GROUPS)];
            let local_omitted_groups = non_empty_groups.len().saturating_sub(visible_groups.len());
            let total_omitted_groups = self
                .dynamic
                .omitted_groups
                .saturating_add(local_omitted_groups);
            let group_overhead = if visible_groups.len() == 1 {
                1 + usize::from(
                    visible_groups[0].omitted_nodes > 0
                        || visible_groups[0].nodes.len() > MAX_TRAY_NODES_SINGLE_GROUP,
                )
            } else {
                1 + visible_groups.len() * 2 + usize::from(total_omitted_groups > 0)
            };
            let per_group_cap = adaptive_tray_nodes_per_group(
                visible_groups.len(),
                reserved_items + group_overhead,
            );

            let build_group_items = |group: &TrayOutboundGroup| -> Vec<ksni::MenuItem<Self>> {
                let (indices, local_omitted) =
                    bounded_tray_indices(&group.nodes, per_group_cap, |n| n.active);
                let group_name = group.name.clone();
                let mut submenu: Vec<ksni::MenuItem<Self>> = indices
                    .into_iter()
                    .map(|idx| {
                        let node = &group.nodes[idx];
                        let g = group_name.clone();
                        let n = node.name.clone();
                        let label = match node.delay_ms {
                            Some(ms) => format!("{} ({ms} ms)", node.name),
                            None => node.name.clone(),
                        };
                        CheckmarkItem {
                            label,
                            checked: node.active,
                            activate: Box::new(move |this: &mut Self, _token| {
                                this.send_rich(TrayRichAction::SelectOutboundNode {
                                    group: g.clone(),
                                    node: n.clone(),
                                });
                            }),
                            ..Default::default()
                        }
                        .into()
                    })
                    .collect();
                let total_omitted = group.omitted_nodes.saturating_add(local_omitted);
                if total_omitted > 0 {
                    submenu.push(
                        StandardItem {
                            label: self.dynamic.format_omitted_label(total_omitted),
                            enabled: false,
                            ..Default::default()
                        }
                        .into(),
                    );
                }
                submenu
            };

            if visible_groups.len() == 1 {
                let group = visible_groups[0];
                let title_prefix = if group.name.eq_ignore_ascii_case("GLOBAL") {
                    self.dynamic.outbound_label.as_str()
                } else {
                    group.name.as_str()
                };
                let label = match group.selected.as_deref() {
                    Some(sel) if !sel.is_empty() => format!("{title_prefix}: {sel}"),
                    _ => title_prefix.to_owned(),
                };
                items.push(
                    Submenu {
                        label,
                        submenu: build_group_items(group),
                        ..Default::default()
                    }
                    .into(),
                );
            } else {
                let parent_prefix = if self.dynamic.proxies_label.trim().is_empty() {
                    self.dynamic.outbound_label.as_str()
                } else {
                    self.dynamic.proxies_label.as_str()
                };
                let parent_label = match visible_groups[0].selected.as_deref() {
                    Some(sel) if !sel.is_empty() => format!("{parent_prefix}: {sel}"),
                    _ => parent_prefix.to_owned(),
                };
                let mut parent_items: Vec<ksni::MenuItem<Self>> = visible_groups
                    .iter()
                    .copied()
                    .map(|group| {
                        let group_label = match group.selected.as_deref() {
                            Some(sel) if !sel.is_empty() => format!("{} · {sel}", group.name),
                            _ => group.name.clone(),
                        };
                        Submenu {
                            label: group_label,
                            submenu: build_group_items(group),
                            ..Default::default()
                        }
                        .into()
                    })
                    .collect();
                if total_omitted_groups > 0 {
                    parent_items.push(
                        StandardItem {
                            label: self.dynamic.format_omitted_label(total_omitted_groups),
                            enabled: false,
                            ..Default::default()
                        }
                        .into(),
                    );
                }
                items.push(
                    Submenu {
                        label: parent_label,
                        submenu: parent_items,
                        ..Default::default()
                    }
                    .into(),
                );
            }
        }

        if self.dynamic.show_copy_terminal_proxy {
            items.push(
                StandardItem {
                    label: self.dynamic.copy_terminal_proxy_label.clone(),
                    activate: Box::new(|this: &mut Self, _token| {
                        this.send_rich(TrayRichAction::CopyTerminalProxyCommand);
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }

        if self.dynamic.show_restart_kernel {
            items.push(
                StandardItem {
                    label: self.dynamic.restart_kernel_label.clone(),
                    activate: Box::new(|this: &mut Self, _token| {
                        this.send_rich(TrayRichAction::RestartKernel);
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }

        if !self.dynamic.more.is_empty() {
            let submenu = self
                .dynamic
                .more
                .iter()
                .map(|item| {
                    let action = item.action.clone();
                    StandardItem {
                        label: item.label.clone(),
                        enabled: item.enabled,
                        activate: Box::new(move |this: &mut Self, _token| {
                            this.send_rich(action.clone());
                        }),
                        ..Default::default()
                    }
                    .into()
                })
                .collect();
            items.push(
                Submenu {
                    label: self.dynamic.more_label.clone(),
                    submenu,
                    ..Default::default()
                }
                .into(),
            );
        }

        items.push(ksni::MenuItem::Separator);
        items.push(
            StandardItem {
                label: self.state.labels.quit.clone(),
                icon_name: "application-exit".into(),
                activate: Box::new(|this: &mut Self, _token| {
                    this.send_basic(TrayAction::Quit);
                }),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

/// Linux `StatusNotifierItem` (`ksni`) tray adapter running over session D-Bus without GTK.
#[cfg(target_os = "linux")]
pub struct LinuxKsniTray {
    cmd_tx: mpsc::UnboundedSender<WorkerCmd>,
    worker: Option<JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for LinuxKsniTray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinuxKsniTray").finish_non_exhaustive()
    }
}

#[cfg(target_os = "linux")]
impl LinuxKsniTray {
    /// Attempts to register the tray icon on the Linux session D-Bus.
    pub fn try_new(action_tx: mpsc::UnboundedSender<TrayAction>) -> Result<Self, SysError> {
        Self::try_new_inner(action_tx, None)
    }

    /// Attempts to register the tray icon on Linux D-Bus with rich dynamic menu actions.
    pub fn try_new_with_rich_actions(
        action_tx: mpsc::UnboundedSender<TrayAction>,
        rich_tx: mpsc::UnboundedSender<TrayRichAction>,
    ) -> Result<Self, SysError> {
        Self::try_new_inner(action_tx, Some(rich_tx))
    }

    fn try_new_inner(
        action_tx: mpsc::UnboundedSender<TrayAction>,
        rich_tx: Option<mpsc::UnboundedSender<TrayRichAction>>,
    ) -> Result<Self, SysError> {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<WorkerCmd>();
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<(), SysError>>(1);

        let worker = std::thread::Builder::new()
            .name("verve-tray-ksni".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = init_tx.send(Err(SysError::Io(err)));
                        return;
                    }
                };

                rt.block_on(async move {
                    let tray = KsniState {
                        state: TrayMenuState {
                            proxy_mode: "rule".into(),
                            ..Default::default()
                        },
                        dynamic: TrayDynamicMenu::default(),
                        tooltip_detail: String::new(),
                        click_debouncer: LeftClickDebouncer::new(TRAY_LEFT_CLICK_DEBOUNCE),
                        action_tx,
                        rich_tx,
                    };
                    let handle = match tray.spawn().await {
                        Ok(handle) => {
                            let _ = init_tx.send(Ok(()));
                            handle
                        }
                        Err(err) => {
                            let _ = init_tx.send(Err(SysError::Tray(err.to_string())));
                            return;
                        }
                    };

                    while let Some(first_cmd) = cmd_rx.recv().await {
                        let mut shutdown = false;
                        let mut latest_state: Option<TrayMenuState> = None;
                        let mut latest_dynamic: Option<TrayDynamicMenu> = None;
                        let mut latest_detail: Option<String> = None;

                        let mut next = Some(first_cmd);
                        while let Some(cmd) = next {
                            match cmd {
                                WorkerCmd::Update(s) => latest_state = Some(*s),
                                WorkerCmd::UpdateDynamic(d) => latest_dynamic = Some(*d),
                                WorkerCmd::UpdateTooltipDetail(t) => latest_detail = Some(t),
                                WorkerCmd::Shutdown => {
                                    shutdown = true;
                                    break;
                                }
                            }
                            next = cmd_rx.try_recv().ok();
                        }
                        if shutdown {
                            break;
                        }
                        if latest_state.is_some()
                            || latest_dynamic.is_some()
                            || latest_detail.is_some()
                        {
                            let _ = handle
                                .update(move |tray: &mut KsniState| {
                                    if let Some(s) = latest_state {
                                        tray.state = s;
                                    }
                                    if let Some(d) = latest_dynamic {
                                        tray.dynamic = d;
                                    }
                                    if let Some(t) = latest_detail {
                                        tray.tooltip_detail = t;
                                    }
                                })
                                .await;
                        }
                    }

                    handle.shutdown().await;
                });
            })?;

        init_rx
            .recv()
            .map_err(|_| SysError::Tray("ksni tray worker exited during startup".into()))??;

        Ok(Self {
            cmd_tx,
            worker: Some(worker),
        })
    }
}

#[cfg(target_os = "linux")]
impl TrayBackend for LinuxKsniTray {
    fn update_state(&mut self, state: &TrayMenuState) -> Result<(), SysError> {
        self.cmd_tx
            .send(WorkerCmd::Update(Box::new(state.clone())))
            .map_err(|_| SysError::Tray("ksni tray worker is no longer running".into()))
    }

    fn update_dynamic_menu(&mut self, menu: &TrayDynamicMenu) -> Result<(), SysError> {
        self.cmd_tx
            .send(WorkerCmd::UpdateDynamic(Box::new(menu.clone())))
            .map_err(|_| SysError::Tray("ksni tray worker is no longer running".into()))
    }

    fn update_tooltip_detail(&mut self, detail: &str) -> Result<(), SysError> {
        self.cmd_tx
            .send(WorkerCmd::UpdateTooltipDetail(detail.to_owned()))
            .map_err(|_| SysError::Tray("ksni tray worker is no longer running".into()))
    }
}

#[cfg(target_os = "linux")]
impl Drop for LinuxKsniTray {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(WorkerCmd::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
