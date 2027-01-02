use crate::features::settings::validators::open_path_or_url_in_os;
use crate::features::settings::{
    Field, SettingsView, editorial_list_section, setting_action_item, setting_content_item,
    setting_switch_tile,
};
use crate::shell::nav::{github_icon, symbol_icon};
use crate::shell::{ConfirmDialogSpec, open_update_dialog};
use gpui::{Context, IntoElement, ParentElement, Styled, Window, div, px};
use gpui_material::theme::ColorRole;
use gpui_material::{Button, ControlSize, ListSection, Text};
use gpui_material_symbols::Symbol;
use verve_core::{DEFAULT_GITHUB_REPO_URL, SettingsSlice, UpdateCheckResult, UpdateStage};
use verve_ui_kit::{SoftBurstEmblem, TonalPill, TonalPillTone, VerveLogoMark, theme_tokens};

impl SettingsView {
    /// Returns the latest update check result, if [`Self::check_for_updates`] has completed.
    pub fn update_check_result(&self) -> Option<&UpdateCheckResult> {
        self.maintenance.update_check_result.as_ref()
    }

    /// Queries upstream GitHub Releases for a newer version of Verve and opens the CHANGELOG
    /// Update Dialog immediately when a newer release is available.
    pub fn check_for_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.maintenance.checking_updates {
            return;
        }
        self.maintenance.checking_updates = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_check_for_updates().await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.maintenance.checking_updates = false;
                        match res {
                            Ok(result) => {
                                let has_update = result.has_update;
                                let current_version = result.current_version.clone();
                                this.maintenance.update_check_result = Some(result);
                                if has_update {
                                    this.open_update_changelog_dialog(window, cx);
                                } else {
                                    this.commands.notify_info(
                                        rust_i18n::t!(
                                            "settings.maintenance.about.up_to_date_toast",
                                            version = current_version.as_str()
                                        )
                                        .into_owned(),
                                    );
                                }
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

    /// Opens the centered Update Dialog showing CHANGELOG and download/install controls.
    pub fn open_update_changelog_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = open_update_dialog(
            self.store.clone(),
            self.commands.clone(),
            self.shell.clone(),
            window,
            cx,
        );
    }

    /// Toggles automatic startup update checks (`local.auto_check_updates`).
    pub fn toggle_auto_check_updates(&self, enabled: bool) {
        self.commands.set_auto_check_updates(enabled);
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
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| match res {
                        Ok(()) => {
                            this.clear_all_dirty();
                            this.sync_appearance_from_store(window, cx);
                            this.commands.notify_info(
                                rust_i18n::t!(
                                    "settings.maintenance.updates_reset.reset_done_toast"
                                )
                                .into_owned(),
                            );
                            cx.notify();
                        }
                        Err(err) => {
                            this.commands.notify_core_error(&err);
                        }
                    });
                });
            })
            .detach();
    }

    pub(super) fn render_about_section(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let update_state = self.store.read(cx).runtime().update.clone();
        let latest_result = update_state
            .latest
            .as_ref()
            .or(self.maintenance.update_check_result.as_ref());
        let is_checking = self.maintenance.checking_updates
            || matches!(update_state.stage, UpdateStage::Checking);
        let auto_check_updates = settings.local.auto_check_updates;
        let has_available_update = latest_result.is_some_and(|r| r.has_update);

        let version_badge = TonalPill::new(
            rust_i18n::t!(
                "settings.maintenance.about.version_badge",
                version = env!("CARGO_PKG_VERSION")
            )
            .into_owned(),
        )
        .tone(TonalPillTone::Secondary);

        let status_pill: Option<TonalPill> = match &update_state.stage {
            UpdateStage::Downloading {
                downloaded_bytes,
                total_bytes,
            } => {
                let pct = total_bytes
                    .filter(|&t| t > 0)
                    .map(|t| ((*downloaded_bytes as f64 / t as f64) * 100.0).round() as u32)
                    .unwrap_or(0);
                Some(
                    TonalPill::new(
                        rust_i18n::t!(
                            "settings.maintenance.about.downloading_badge",
                            percent = pct
                        )
                        .into_owned(),
                    )
                    .tone(TonalPillTone::Primary),
                )
            }
            UpdateStage::ReadyToInstall { .. } => Some(
                TonalPill::new(
                    rust_i18n::t!("settings.maintenance.about.ready_to_install_badge").into_owned(),
                )
                .tone(TonalPillTone::Success)
                .leading_dot(true),
            ),
            _ => latest_result.map(|result| {
                if result.has_update {
                    TonalPill::new(
                        rust_i18n::t!(
                            "settings.maintenance.updates_reset.update_available_title",
                            latest = result.latest_version.as_str()
                        )
                        .into_owned(),
                    )
                    .tone(TonalPillTone::Primary)
                    .leading_dot(true)
                } else {
                    TonalPill::new(
                        rust_i18n::t!("settings.maintenance.updates_reset.up_to_date_title")
                            .into_owned(),
                    )
                    .tone(TonalPillTone::Success)
                    .leading_icon(symbol_icon(Symbol::CHECK).size(px(14.0)))
                }
            }),
        };

        let mut identity_meta = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .min_w_0()
            .child(
                Text::title_large(
                    rust_i18n::t!("settings.maintenance.about.app_name").into_owned(),
                )
                .emphasized(true)
                .color(ColorRole::OnSurface),
            )
            .child(version_badge);
        if let Some(pill) = status_pill {
            identity_meta = identity_meta.child(pill);
        }

        let check_view = cx.weak_entity();
        let check_label =
            rust_i18n::t!("settings.maintenance.about.check_updates_btn").into_owned();
        let check_btn = if has_available_update {
            Button::text("settings-check-updates", check_label)
        } else {
            Button::tonal("settings-check-updates", check_label)
        }
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::REFRESH))
        .loading(is_checking)
        .on_activate(move |window, cx| {
            let _ = check_view.update(cx, |this, cx| {
                this.check_for_updates(window, cx);
            });
        });

        let mut trailing_actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(check_btn);

        if let Some(result) = latest_result
            && result.has_update
        {
            let view_update_ent = cx.weak_entity();
            trailing_actions = trailing_actions.child(
                Button::filled(
                    "settings-view-update-dialog",
                    rust_i18n::t!(
                        "settings.maintenance.about.view_update_btn",
                        latest = result.latest_version.as_str()
                    )
                    .into_owned(),
                )
                .size(ControlSize::Small)
                .leading_icon(symbol_icon(Symbol::SYSTEM_UPDATE_ALT))
                .on_activate(move |window, cx| {
                    let _ = view_update_ent.update(cx, |this, cx| {
                        this.open_update_changelog_dialog(window, cx);
                    });
                }),
            );
        }

        let brand_emblem = SoftBurstEmblem::new("settings-about-emblem")
            .size(px(52.0))
            .breathing(false)
            .container_color(tokens.primary_container)
            .center_content(
                VerveLogoMark::new()
                    .id("settings-about-logo-mark")
                    .size(px(30.0)),
            );

        let brand_row = setting_content_item(
            "settings-about-brand-row",
            rust_i18n::t!("settings.maintenance.about.app_name").into_owned(),
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(14.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(14.0))
                        .min_w_0()
                        .child(brand_emblem)
                        .child(identity_meta),
                )
                .child(div().flex_none().child(trailing_actions)),
            &tokens,
        );

        let auto_check_view = cx.weak_entity();
        let auto_check_row = setting_switch_tile(
            "settings-auto-check-updates",
            rust_i18n::t!("settings.maintenance.about.auto_check_updates").into_owned(),
            auto_check_updates,
            false,
            &tokens,
            move |enabled, _, cx| {
                let _ = auto_check_view.update(cx, |this, _| {
                    this.toggle_auto_check_updates(enabled);
                });
            },
        );

        let repo_commands = self.commands.clone();
        let repo_btn = Button::text(
            "settings-about-github-repo",
            rust_i18n::t!("settings.maintenance.about.repo_short").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(github_icon())
        .trailing_icon(symbol_icon(Symbol::OPEN_IN_NEW))
        .on_activate(move |_, _| {
            if let Err(err) = open_path_or_url_in_os(DEFAULT_GITHUB_REPO_URL) {
                repo_commands.notify_error(err.to_string());
            }
        });

        let repo_row = setting_action_item(
            "settings-about-repo-row",
            rust_i18n::t!("settings.maintenance.about.repo_label").into_owned(),
            None,
            repo_btn,
            &tokens,
        );

        let section = ListSection::segmented("settings-about-list")
            .item(brand_row)
            .item(self.target_switch(Field::AutoUpdate, auto_check_row))
            .item(repo_row);

        editorial_list_section(
            rust_i18n::t!("settings.maintenance.about.title").into_owned(),
            None,
            section,
        )
    }
}
