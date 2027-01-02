use super::compatibility;
use crate::features::settings::{
    Field, SettingsView, editorial_list_section, editorial_text_field, setting_content_item,
    validation_error_pill,
};
use crate::shell::nav::symbol_icon;
use gpui::prelude::FluentBuilder;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, SharedString, Styled, Window, div, px,
};
use gpui_material::{Button, ControlSize, ListSection, Tooltip};
use gpui_material_symbols::Symbol;
use std::path::Path;
use verve_core::{MihomoBinaryResolution, SettingsSlice};
use verve_ui_kit::{TonalPill, TonalPillTone, theme_tokens};

impl SettingsView {
    /// Returns the inline validation/apply error for the custom Mihomo binary path, if any.
    #[must_use]
    pub fn kernel_binary_error(&self) -> Option<&str> {
        self.kernel.binary_path_error.as_deref()
    }

    /// Updates the custom Mihomo binary path draft input programmatically.
    pub fn set_kernel_binary_path_draft(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let field = self
            .kernel
            .ensure_inputs(&settings, window, cx)
            .mihomo_binary_path
            .clone();
        let value = value.into();
        field.update(cx, |state, cx| state.set_value(value, window, cx));
        self.kernel.dirty.mihomo_binary_path = true;
        self.kernel.compatibility = None;
        self.kernel.binary_path_error = None;
        cx.notify();
    }

    /// Validates and persists the custom Mihomo binary path (`None` when empty -> auto-detect).
    pub fn apply_kernel_binary_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.kernel_candidate(cx);
        self.save_kernel_candidate(target, window, cx);
    }

    /// Clears the custom path, retaining the current draft if persistence fails.
    pub fn reset_kernel_binary_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_kernel_candidate(None, window, cx);
    }

    pub(super) fn render_kernel_binary_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let Some(inputs) = self.kernel.inputs.as_ref() else {
            return div().into_any_element();
        };

        let resolution = self.store.read(cx).runtime().kernel_binary.clone();
        let (pill_label, pill_tone) = match &resolution {
            MihomoBinaryResolution::Sidecar(_) => (
                rust_i18n::t!("settings.kernel.binary_source_sidecar").into_owned(),
                TonalPillTone::Success,
            ),
            MihomoBinaryResolution::Custom(_) => (
                rust_i18n::t!("settings.kernel.binary_source_custom").into_owned(),
                TonalPillTone::Primary,
            ),
            MihomoBinaryResolution::SystemPath(_) => (
                rust_i18n::t!("settings.kernel.binary_source_system").into_owned(),
                TonalPillTone::Secondary,
            ),
            MihomoBinaryResolution::NotFound => (
                rust_i18n::t!("settings.kernel.binary_source_missing").into_owned(),
                TonalPillTone::Error,
            ),
        };

        let status_pill = div()
            .id("settings-kernel-binary-status")
            .child(TonalPill::new(pill_label).tone(pill_tone).leading_dot(true));

        let header_trailing = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .when_some(resolution.path(), |el, path| {
                let compact = compact_binary_label(path);
                let full_tip = path.display().to_string();
                el.child(Tooltip::plain(
                    "settings-kernel-binary-resolved-path",
                    TonalPill::new(compact).tone(TonalPillTone::Neutral),
                    full_tip,
                ))
            })
            .child(status_pill)
            .into_any_element();

        let path_field = editorial_text_field(
            "settings-kernel-binary-path",
            rust_i18n::t!("settings.kernel.binary_path_label").into_owned(),
            &inputs.mihomo_binary_path,
            &tokens,
        )
        .invalid(self.kernel.binary_path_error.is_some());

        let apply_view = cx.weak_entity();
        let bin_busy = self.kernel.binary_path_saving;
        let check = self.compatibility_button(cx);
        let apply_btn = Button::filled(
            "settings-kernel-binary-apply",
            rust_i18n::t!("settings.kernel.binary_apply").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CHECK))
        .disabled(
            self.kernel.checking
                || !self.kernel.dirty.mihomo_binary_path
                || !self.can_apply_candidate(cx),
        )
        .loading(bin_busy)
        .on_activate(move |window, cx| {
            let _ = apply_view.update(cx, |this, cx| {
                this.apply_kernel_binary_path(window, cx);
            });
        });

        let has_custom = settings.local.mihomo_binary_path.is_some();
        let reset_view = cx.weak_entity();
        let reset_btn = has_custom.then(|| {
            Button::tonal(
                "settings-kernel-binary-reset",
                rust_i18n::t!("settings.kernel.binary_reset").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::RESTART_ALT))
            .disabled(self.kernel.binary_path_saving || self.kernel.checking)
            .on_activate(move |window, cx| {
                let _ = reset_view.update(cx, |this, cx| {
                    this.reset_kernel_binary_path(window, cx);
                });
            })
        });

        let mut path_content = div()
            .w_full()
            .flex()
            .flex_col()
            .child(self.target(Field::KernelPath, path_field));
        if let Some(err) = self.kernel.binary_path_error.as_ref() {
            path_content =
                path_content.child(div().pt(px(8.0)).child(validation_error_pill(err.clone())));
        }
        let path_row = setting_content_item(
            "settings-kernel-binary-path-row",
            rust_i18n::t!("settings.kernel.binary_path_label").into_owned(),
            path_content,
            &tokens,
        );

        let action_row = setting_content_item(
            "settings-kernel-binary-actions-row",
            rust_i18n::t!("settings.kernel.binary_apply").into_owned(),
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .when_some(reset_btn, |el, btn| el.child(btn))
                .child(check)
                .child(apply_btn),
            &tokens,
        );

        let mut section = ListSection::segmented("settings-kernel-binary-list")
            .item(path_row)
            .item(action_row);
        if let Some(report) = self.kernel.compatibility.as_ref() {
            section = section.item(setting_content_item(
                "kernel-checks",
                rust_i18n::t!("settings.kernel.compat_title").into_owned(),
                compatibility::summary(report),
                &tokens,
            ));
        }

        editorial_list_section(
            rust_i18n::t!("settings.kernel.binary_title").into_owned(),
            Some(header_trailing),
            section,
        )
        .into_any_element()
    }
}

fn compact_binary_label(path: &Path) -> String {
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy())
        .unwrap_or_else(|| path.to_string_lossy());
    if let Some(parent_name) = path.parent().and_then(|p| p.file_name()) {
        format!("{}/{}", parent_name.to_string_lossy(), file_name)
    } else {
        file_name.into_owned()
    }
}
