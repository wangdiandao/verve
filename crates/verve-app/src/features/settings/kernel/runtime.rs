use crate::features::settings::dns_sheet::ActiveRuntimePreviewSheet;
use crate::features::settings::{
    Field, SettingsView, editorial_list_section, setting_choice_tile, setting_content_item,
    tonal_banner,
};
use crate::shell::SideSheetSpec;
use crate::shell::nav::symbol_icon;
use gpui::{AppContext, Context, IntoElement, ParentElement, Styled, Window, div, px};
use gpui_material::{Button, ChoiceOption, ControlSize, ListSection, SemanticTone};
use gpui_material_symbols::Symbol;
use verve_core::{GeoDataState, KernelTransitionState};
use verve_ui_kit::theme_tokens;

impl SettingsView {
    /// Starts or stops the proxy kernel asynchronously with an in-flight guard.
    pub fn trigger_kernel_power_toggle(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.kernel.is_kernel_lifecycle_busy() {
            return false;
        }
        let was_running = self.store.read(cx).runtime().kernel_running;
        self.kernel.kernel_power_busy = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res: Result<(), _> = if was_running {
                    commands.request_stop_kernel().await
                } else {
                    commands.request_start_kernel().await.map(|_| ())
                };
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel.kernel_power_busy = false;
                        match res {
                            Ok(()) => {
                                let toast_key = if was_running {
                                    "settings.kernel.kernel_stopped_toast"
                                } else {
                                    "settings.kernel.kernel_started_toast"
                                };
                                this.commands
                                    .notify_info(rust_i18n::t!(toast_key).into_owned());
                            }
                            Err(err) => {
                                this.commands.notify_core_error(&err);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    /// Restarts the proxy kernel asynchronously with an in-flight guard.
    pub fn trigger_kernel_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.kernel.is_kernel_lifecycle_busy() {
            return false;
        }
        self.kernel.kernel_restarting = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_restart_kernel().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel.kernel_restarting = false;
                        match res {
                            Ok(_) => {
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.kernel.kernel_restarted_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.commands.notify_core_error(&err);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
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
        if self.kernel.geodata_updating {
            return;
        }
        self.kernel.geodata_updating = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_update_geodata().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel.geodata_updating = false;
                        match res {
                            Ok(()) => {
                                let toast_key = if matches!(
                                    this.store.read(cx).runtime().geo_data,
                                    GeoDataState::PendingRestart { .. }
                                ) {
                                    "settings.kernel.geodata_pending_restart_toast"
                                } else {
                                    "settings.kernel.geodata_updated_toast"
                                };
                                this.commands
                                    .notify_info(rust_i18n::t!(toast_key).into_owned());
                            }
                            Err(err) => {
                                this.commands.notify_core_error(&err);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    pub(super) fn render_geodata_runtime_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let runtime = self.store.read(cx).runtime().clone();
        let syncable = self.store.read(cx).settings().syncable.clone();
        let kernel_running = runtime.kernel_running;
        let lifecycle_busy =
            self.kernel.is_kernel_lifecycle_busy() || runtime.kernel_transition.is_busy();

        let geo_view = cx.weak_entity();
        let geo_busy = self.kernel.geodata_updating
            || matches!(runtime.geo_data, GeoDataState::Downloading { .. });
        let geodata_btn = Button::tonal(
            "settings-update-geodata",
            rust_i18n::t!("settings.kernel.update_geodata").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CLOUD_DOWNLOAD))
        .loading(geo_busy)
        .disabled(lifecycle_busy || geo_busy)
        .on_activate(move |window, cx| {
            let _ = geo_view.update(cx, |this, cx| {
                this.trigger_update_geodata(window, cx);
            });
        });

        let geo_interval_cmd = self.commands.clone();
        let current_geo_interval = match syncable.geo_auto_update_interval_days {
            0 => "0",
            3 => "3",
            14 => "14",
            30 => "30",
            _ => "7",
        };
        let geo_auto_update_tile = setting_choice_tile(
            "settings-geo-auto-update-interval",
            rust_i18n::t!("settings.kernel.geo_auto_update_label").into_owned(),
            [
                ChoiceOption::new(
                    "0",
                    rust_i18n::t!("settings.kernel.geo_auto_update.off").into_owned(),
                ),
                ChoiceOption::new(
                    "3",
                    rust_i18n::t!("settings.kernel.geo_auto_update.days_3").into_owned(),
                ),
                ChoiceOption::new(
                    "7",
                    rust_i18n::t!("settings.kernel.geo_auto_update.days_7").into_owned(),
                ),
                ChoiceOption::new(
                    "14",
                    rust_i18n::t!("settings.kernel.geo_auto_update.days_14").into_owned(),
                ),
                ChoiceOption::new(
                    "30",
                    rust_i18n::t!("settings.kernel.geo_auto_update.days_30").into_owned(),
                ),
            ],
            current_geo_interval,
            &tokens,
            move |selected, _, _| {
                if let Ok(days) = selected.parse::<u32>() {
                    geo_interval_cmd.set_geo_auto_update_interval_days(days);
                }
            },
        );

        let preview_view = cx.weak_entity();
        let preview_btn = Button::tonal(
            "settings-preview-active-yaml",
            rust_i18n::t!("settings.kernel.preview_active_yaml").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::DESCRIPTION))
        .on_activate(move |window, cx| {
            let _ = preview_view.update(cx, |this, cx| {
                this.open_active_yaml_preview(window, cx);
            });
        });

        let power_view = cx.weak_entity();
        let power_busy = self.kernel.kernel_power_busy
            || matches!(
                runtime.kernel_transition,
                KernelTransitionState::Starting | KernelTransitionState::Stopping
            );
        let power_label = if kernel_running {
            rust_i18n::t!("settings.kernel.stop_kernel").into_owned()
        } else {
            rust_i18n::t!("settings.kernel.start_kernel").into_owned()
        };
        let power_icon = if kernel_running {
            symbol_icon(Symbol::STOP)
        } else {
            symbol_icon(Symbol::PLAY_ARROW)
        };
        let power_btn = if kernel_running {
            Button::tonal("settings-kernel-power-toggle", power_label).tone(SemanticTone::Danger)
        } else {
            Button::filled("settings-kernel-power-toggle", power_label)
        }
        .size(ControlSize::Small)
        .leading_icon(power_icon)
        .loading(power_busy)
        .disabled(lifecycle_busy && !power_busy)
        .on_activate(move |window, cx| {
            let _ = power_view.update(cx, |this, cx| {
                this.trigger_kernel_power_toggle(window, cx);
            });
        });

        let restart_view = cx.weak_entity();
        let restart_busy = self.kernel.kernel_restarting
            || matches!(runtime.kernel_transition, KernelTransitionState::Restarting);
        let restart_btn = Button::tonal(
            "settings-kernel-restart",
            rust_i18n::t!("settings.kernel.restart_kernel").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::RESTART_ALT))
        .loading(restart_busy)
        .disabled(lifecycle_busy && !restart_busy)
        .on_activate(move |window, cx| {
            let _ = restart_view.update(cx, |this, cx| {
                this.trigger_kernel_restart(window, cx);
            });
        });

        let mut section = ListSection::segmented("settings-kernel-runtime-list");

        if let Some(exit_reason) = self.visible_service_last_exit_reason(&runtime) {
            let dismiss_view = cx.weak_entity();
            section = section.item(setting_content_item(
                "settings-kernel-last-exit-row",
                rust_i18n::t!("settings.service.last_exit_reason_title").into_owned(),
                tonal_banner(
                    "settings-kernel-service-last-exit-reason",
                    exit_reason,
                    SemanticTone::Warning,
                )
                .title(rust_i18n::t!("settings.service.last_exit_reason_title").into_owned())
                .icon(symbol_icon(Symbol::WARNING))
                .dismiss_label(rust_i18n::t!("settings.service.dismiss_last_exit").into_owned())
                .on_dismiss(move |_, cx| {
                    let _ = dismiss_view.update(cx, |this, cx| {
                        this.dismiss_service_last_exit_reason(cx);
                    });
                }),
                &tokens,
            ));
        }

        if let GeoDataState::PendingRestart { pending_count } = runtime.geo_data {
            let apply_view = cx.weak_entity();
            let mut banner = tonal_banner(
                "settings-geodata-pending-restart",
                rust_i18n::t!(
                    "settings.kernel.geodata_pending_restart_banner",
                    count = pending_count
                )
                .into_owned(),
                SemanticTone::Warning,
            )
            .icon(symbol_icon(Symbol::UPDATE));
            if kernel_running {
                banner = banner.action(
                    rust_i18n::t!("settings.kernel.geodata_restart_apply_btn").into_owned(),
                    move |window, cx| {
                        let _ = apply_view.update(cx, |this, cx| {
                            this.trigger_kernel_restart(window, cx);
                        });
                    },
                );
            }
            section = section.item(setting_content_item(
                "settings-geodata-pending-row",
                rust_i18n::t!("settings.kernel.update_geodata").into_owned(),
                banner,
                &tokens,
            ));
        }

        section = section
            .item(self.target_choice(Field::GeoUpdate, geo_auto_update_tile))
            .item(setting_content_item(
                "settings-kernel-runtime-actions-row",
                rust_i18n::t!("settings.kernel.runtime_title").into_owned(),
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(power_btn)
                    .child(restart_btn)
                    .child(self.target(Field::GeoData, geodata_btn))
                    .child(self.target(Field::ActiveYaml, preview_btn)),
                &tokens,
            ));

        editorial_list_section(
            rust_i18n::t!("settings.kernel.runtime_title").into_owned(),
            None,
            section,
        )
    }
}
