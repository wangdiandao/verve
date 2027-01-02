use crate::features::settings::{
    Field, SettingsView, editorial_list_section, setting_control_item, setting_switch_tile,
};
use gpui::{Context, IntoElement};
use gpui_material::{ControlSize, ListSection};
use verve_core::SettingsSlice;
use verve_ui_kit::{ModeButtonGroup, ModeOption, theme_tokens};

impl SettingsView {
    pub(super) fn render_language_startup_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let syncable = &settings.syncable;
        let local = &settings.local;

        let current_locale =
            crate::i18n::AppLocale::from_config_str(&syncable.locale).unwrap_or_default();
        let locale_commands = self.commands.clone();
        let locale_selector = ModeButtonGroup::new(
            "settings-locale",
            rust_i18n::t!("settings.general.language").into_owned(),
            [
                ModeOption::new("zh-CN", rust_i18n::t!("settings.locale.zh_cn").into_owned()),
                ModeOption::new("en-US", rust_i18n::t!("settings.locale.en_us").into_owned()),
            ],
        )
        .size(ControlSize::Small)
        .track_color(Some(tokens.surface_container_high))
        .selected(current_locale.as_config_str())
        .on_change(move |selected, _, cx| {
            if let Some(locale) = crate::i18n::AppLocale::from_config_str(selected.as_ref()) {
                let tag = locale.as_config_str();
                crate::i18n::apply_locale(tag);
                crate::i18n::sync_editor_labels(cx);
                crate::i18n::sync_material_strings(cx);
                locale_commands.set_locale(tag);
                cx.refresh_windows();
            }
        });

        let autolaunch_commands = self.commands.clone();
        let auto_launch_row = setting_switch_tile(
            "settings-auto-launch",
            rust_i18n::t!("settings.machine.auto_launch").into_owned(),
            local.auto_launch,
            false,
            &tokens,
            move |enabled, _, _| {
                autolaunch_commands.set_auto_launch(enabled);
            },
        );

        let silent_commands = self.commands.clone();
        let silent_start_row = setting_switch_tile(
            "settings-silent-start",
            rust_i18n::t!("settings.machine.silent_start").into_owned(),
            local.silent_start,
            false,
            &tokens,
            move |enabled, _, _| {
                silent_commands.set_silent_start(enabled);
            },
        );

        let confirm_exit_commands = self.commands.clone();
        let confirm_on_exit_row = setting_switch_tile(
            "settings-confirm-on-exit",
            rust_i18n::t!("settings.machine.confirm_on_exit").into_owned(),
            syncable.confirm_on_exit,
            false,
            &tokens,
            move |enabled, _, _| {
                confirm_exit_commands.set_confirm_on_exit(enabled);
            },
        );

        let section = ListSection::segmented("settings-general-list")
            .item(setting_control_item(
                "settings-locale-row",
                rust_i18n::t!("settings.general.language").into_owned(),
                self.target(Field::Language, locale_selector),
                &tokens,
            ))
            .item(self.target_switch(Field::AutoLaunch, auto_launch_row))
            .item(self.target_switch(Field::SilentStart, silent_start_row))
            .item(self.target_switch(Field::ConfirmExit, confirm_on_exit_row));

        editorial_list_section(
            rust_i18n::t!("settings.general.title").into_owned(),
            None,
            section,
        )
    }
}
