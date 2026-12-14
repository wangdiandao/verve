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
    TrayAction, TrayBackend, TrayDynamicMenu, TrayMenuState, TrayRichAction, render_tray_icon_rgba,
};

#[cfg(target_os = "linux")]
const ICON_SIZE: u32 = 32;
#[cfg(target_os = "linux")]
const MAX_TRAY_PROFILES: usize = 30;
#[cfg(target_os = "linux")]
const MAX_TRAY_OUTBOUND_NODES: usize = 50;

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

    fn activate(&mut self, _x: i32, _y: i32) {
        self.send_basic(TrayAction::ToggleWindow);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;

        let mut items: Vec<ksni::MenuItem<Self>> = vec![
            StandardItem {
                label: if self.state.window_visible {
                    self.state.labels.hide_window.clone()
                } else {
                    self.state.labels.show_window.clone()
                },
                activate: Box::new(|this: &mut Self| {
                    this.send_basic(TrayAction::ToggleWindow);
                }),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            RadioGroup {
                selected: self.mode_index(),
                select: Box::new(|this: &mut Self, idx| {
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
                activate: Box::new(|this: &mut Self| {
                    this.send_basic(TrayAction::ToggleSystemProxy);
                }),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: self.state.labels.tun_mode.clone(),
                checked: self.state.tun_enabled,
                activate: Box::new(|this: &mut Self| {
                    this.send_basic(TrayAction::ToggleTun);
                }),
                ..Default::default()
            }
            .into(),
        ];

        let has_dynamic = !self.dynamic.profiles.is_empty()
            || self.dynamic.primary_group.is_some()
            || self.dynamic.show_restart_kernel
            || !self.dynamic.more.is_empty();
        if has_dynamic {
            items.push(ksni::MenuItem::Separator);
        }

        if !self.dynamic.profiles.is_empty() {
            let mut submenu: Vec<ksni::MenuItem<Self>> = self
                .dynamic
                .profiles
                .iter()
                .take(MAX_TRAY_PROFILES)
                .map(|profile| {
                    let id = profile.id.clone();
                    CheckmarkItem {
                        label: profile.name.clone(),
                        checked: profile.active,
                        activate: Box::new(move |this: &mut Self| {
                            this.send_rich(TrayRichAction::SelectProfile(id.clone()));
                        }),
                        ..Default::default()
                    }
                    .into()
                })
                .collect();
            let omitted = self
                .dynamic
                .profiles
                .len()
                .saturating_sub(MAX_TRAY_PROFILES);
            if omitted > 0 {
                submenu.push(
                    StandardItem {
                        label: format!("… (+{omitted} more)"),
                        enabled: false,
                        ..Default::default()
                    }
                    .into(),
                );
            }
            items.push(
                SubMenu {
                    label: self.dynamic.profiles_label.clone(),
                    submenu,
                    ..Default::default()
                }
                .into(),
            );
        }

        if let Some(group) = self.dynamic.primary_group.as_ref()
            && !group.nodes.is_empty()
        {
            let group_name = group.name.clone();
            let mut submenu: Vec<ksni::MenuItem<Self>> = group
                .nodes
                .iter()
                .take(MAX_TRAY_OUTBOUND_NODES)
                .map(|node| {
                    let g = group_name.clone();
                    let n = node.name.clone();
                    let label = match node.delay_ms {
                        Some(ms) => format!("{} ({ms} ms)", node.name),
                        None => node.name.clone(),
                    };
                    CheckmarkItem {
                        label,
                        checked: node.active,
                        activate: Box::new(move |this: &mut Self| {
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
            let omitted = group.nodes.len().saturating_sub(MAX_TRAY_OUTBOUND_NODES);
            if omitted > 0 {
                submenu.push(
                    StandardItem {
                        label: format!("… (+{omitted} more)"),
                        enabled: false,
                        ..Default::default()
                    }
                    .into(),
                );
            }
            let label = match group.selected.as_deref() {
                Some(sel) if !sel.is_empty() => format!("{}: {sel}", self.dynamic.outbound_label),
                _ => self.dynamic.outbound_label.clone(),
            };
            items.push(
                SubMenu {
                    label,
                    submenu,
                    ..Default::default()
                }
                .into(),
            );
        }

        if self.dynamic.show_restart_kernel {
            items.push(
                StandardItem {
                    label: self.dynamic.restart_kernel_label.clone(),
                    activate: Box::new(|this: &mut Self| {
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
                        activate: Box::new(move |this: &mut Self| {
                            this.send_rich(action.clone());
                        }),
                        ..Default::default()
                    }
                    .into()
                })
                .collect();
            items.push(
                SubMenu {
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
                activate: Box::new(|this: &mut Self| {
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

                    while let Some(cmd) = cmd_rx.recv().await {
                        match cmd {
                            WorkerCmd::Update(next_state) => {
                                let _ = handle
                                    .update(move |tray: &mut KsniState| {
                                        tray.state = *next_state;
                                    })
                                    .await;
                            }
                            WorkerCmd::UpdateDynamic(next_dynamic) => {
                                let _ = handle
                                    .update(move |tray: &mut KsniState| {
                                        tray.dynamic = *next_dynamic;
                                    })
                                    .await;
                            }
                            WorkerCmd::UpdateTooltipDetail(detail) => {
                                let _ = handle
                                    .update(move |tray: &mut KsniState| {
                                        tray.tooltip_detail = detail;
                                    })
                                    .await;
                            }
                            WorkerCmd::Shutdown => break,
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
