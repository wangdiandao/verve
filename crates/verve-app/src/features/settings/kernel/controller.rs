use crate::features::settings::validators::{generate_controller_secret, parse_list_entries};
use crate::features::settings::{
    Field, SettingsView, editorial_collapsible_colors, editorial_secure_field,
    editorial_text_field, setting_content_item, setting_control_item, setting_switch_tile,
    tonal_banner,
};
use crate::shell::nav::symbol_icon;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, SharedString, Styled, Window, div, px,
};
use gpui_material::theme::{ColorRole, LogicalEdges};
use gpui_material::{Button, ControlSize, ListSection, SemanticTone, Text};
use gpui_material_symbols::Symbol;
use verve_core::SettingsSlice;
use verve_core::config::ExternalControllerConfig;
use verve_ui_kit::{TonalPill, TonalPillTone, editorial_collapsible, theme_tokens};

impl SettingsView {
    /// Returns `true` when the Advanced External TCP Controller section is expanded.
    #[must_use]
    pub const fn is_external_controller_expanded(&self) -> bool {
        self.kernel.external_controller_expanded
    }

    /// Toggles the collapsed/expanded state of the External TCP Controller section.
    pub fn toggle_external_controller_expanded(&mut self, cx: &mut Context<Self>) {
        self.kernel.external_controller_expanded = !self.kernel.external_controller_expanded;
        cx.notify();
    }

    /// Sets the collapsed/expanded state of the External TCP Controller section explicitly.
    pub fn set_external_controller_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        if self.kernel.external_controller_expanded != expanded {
            self.kernel.external_controller_expanded = expanded;
            cx.notify();
        }
    }

    /// Returns the latest external controller validation/apply error message, if any.
    #[must_use]
    pub fn external_controller_error(&self) -> Option<&str> {
        self.kernel.ext_ctrl_error.as_deref()
    }

    /// Updates the draft external controller enable switch state.
    pub fn set_external_controller_enabled_draft(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.kernel.ext_ctrl_enabled_draft = enabled;
        self.kernel.dirty.ext_ctrl_enabled = true;
        self.kernel.ext_ctrl_error = None;
        cx.notify();
    }

    /// Updates the draft external controller CORS private-network switch state.
    pub fn set_external_controller_cors_private_draft(
        &mut self,
        allow_private: bool,
        cx: &mut Context<Self>,
    ) {
        self.kernel.ext_ctrl_cors_private_draft = allow_private;
        self.kernel.dirty.ext_ctrl_cors_private_network = true;
        self.kernel.ext_ctrl_error = None;
        cx.notify();
    }

    /// Programmatically updates the external controller form fields (for tests or helpers).
    #[allow(clippy::too_many_arguments)]
    pub fn set_external_controller_inputs(
        &mut self,
        enabled: bool,
        listen_addr: &str,
        secret: &str,
        cors_origins: &str,
        cors_private: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.store.read(cx).settings().clone();
        let (addr_e, secret_e, cors_e) = {
            let inputs = self.kernel.ensure_inputs(&settings, window, cx);
            (
                inputs.ext_ctrl_listen_addr.clone(),
                inputs.ext_ctrl_secret.clone(),
                inputs.ext_ctrl_cors_origins.clone(),
            )
        };
        self.kernel.ext_ctrl_enabled_draft = enabled;
        self.kernel.ext_ctrl_cors_private_draft = cors_private;
        self.kernel.dirty.ext_ctrl_enabled = true;
        self.kernel.dirty.ext_ctrl_cors_private_network = true;
        addr_e.update(cx, |s, cx| s.set_value(listen_addr.to_owned(), window, cx));
        secret_e.update(cx, |s, cx| s.set_value(secret.to_owned(), window, cx));
        cors_e.update(cx, |s, cx| s.set_value(cors_origins.to_owned(), window, cx));
        self.kernel.dirty.ext_ctrl_listen_addr = true;
        self.kernel.dirty.ext_ctrl_secret = true;
        self.kernel.dirty.ext_ctrl_cors_origins = true;
        self.kernel.ext_ctrl_error = None;
        cx.notify();
    }

    /// Generates a strong random bearer secret and populates the secret input field.
    pub fn generate_external_controller_secret(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let settings = self.store.read(cx).settings().clone();
        let secret_e = self
            .kernel
            .ensure_inputs(&settings, window, cx)
            .ext_ctrl_secret
            .clone();
        let secret = generate_controller_secret();
        secret_e.update(cx, |state, cx| {
            state.set_value(secret.clone(), window, cx);
        });
        self.kernel.dirty.ext_ctrl_secret = true;
        self.kernel.ext_ctrl_error = None;
        cx.notify();
        secret
    }

    /// Validates and persists the opt-in external TCP controller form settings.
    pub fn apply_external_controller_form(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.kernel.ext_ctrl_saving {
            return false;
        }
        let settings = self.store.read(cx).settings().clone();
        let (addr_e, secret_e, cors_e) = {
            let inputs = self.kernel.ensure_inputs(&settings, window, cx);
            (
                inputs.ext_ctrl_listen_addr.clone(),
                inputs.ext_ctrl_secret.clone(),
                inputs.ext_ctrl_cors_origins.clone(),
            )
        };

        let mut cfg = ExternalControllerConfig {
            enabled: self.kernel.ext_ctrl_enabled_draft,
            listen_addr: addr_e.read(cx).value().to_string(),
            secret: secret_e.read(cx).value().to_string(),
            cors_allow_origins: parse_list_entries(cors_e.read(cx).value().as_ref()),
            cors_allow_private_network: self.kernel.ext_ctrl_cors_private_draft,
        };

        if let Err(err) = cfg.normalize_and_validate() {
            self.kernel.ext_ctrl_error = Some(crate::i18n::localize_config_error(&err));
            cx.notify();
            return false;
        }

        self.kernel.ext_ctrl_error = None;
        self.kernel.ext_ctrl_saving = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_update_external_controller_settings(cfg)
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.kernel.ext_ctrl_saving = false;
                        match res {
                            Ok(()) => {
                                this.kernel.ext_ctrl_error = None;
                                this.kernel.dirty.ext_ctrl_enabled = false;
                                this.kernel.dirty.ext_ctrl_listen_addr = false;
                                this.kernel.dirty.ext_ctrl_secret = false;
                                this.kernel.dirty.ext_ctrl_cors_origins = false;
                                this.kernel.dirty.ext_ctrl_cors_private_network = false;
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.external_controller.saved_toast")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.kernel.ext_ctrl_error = Some(msg.clone());
                                this.commands.notify_error(msg);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    pub(super) fn render_external_controller_card(
        &self,
        settings: &SettingsSlice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let saved_enabled = settings.syncable.external_controller.enabled;
        let expanded = self.kernel.external_controller_expanded;
        let ext_ctrl_title: SharedString = rust_i18n::t!("settings.external_controller.title")
            .into_owned()
            .into();

        let status_pill = if saved_enabled {
            let addr = settings.syncable.external_controller.listen_addr.trim();
            let label = if addr.is_empty() {
                rust_i18n::t!("settings.external_controller.status_enabled").into_owned()
            } else {
                addr.to_owned()
            };
            TonalPill::new(label)
                .tone(TonalPillTone::Primary)
                .leading_dot(true)
        } else {
            TonalPill::new(
                rust_i18n::t!("settings.external_controller.status_disabled").into_owned(),
            )
            .tone(TonalPillTone::Neutral)
        };

        let toggle_view = cx.weak_entity();
        let mut collapsible = editorial_collapsible(
            "settings-ext-ctrl-collapsible",
            ext_ctrl_title.clone(),
            expanded,
        )
        .header_content(
            Text::title_small(ext_ctrl_title)
                .emphasized(true)
                .color(ColorRole::OnSurface),
        )
        .trailing(status_pill)
        .colors(editorial_collapsible_colors(&tokens))
        .content_padding(LogicalEdges::new(4.0, 10.0, 10.0, 10.0))
        .on_open_change(move |next_open, _, cx| {
            let _ = toggle_view.update(cx, |this, cx| {
                this.set_external_controller_expanded(next_open, cx);
            });
        });

        if let Some(inputs) = self.kernel.inputs.as_ref() {
            let enable_view = cx.weak_entity();
            let enable_row = setting_switch_tile(
                "settings-ext-ctrl-enabled",
                rust_i18n::t!("settings.external_controller.enabled").into_owned(),
                self.kernel.ext_ctrl_enabled_draft,
                false,
                &tokens,
                move |enabled, _, cx| {
                    let _ = enable_view.update(cx, |this, cx| {
                        this.set_external_controller_enabled_draft(enabled, cx);
                    });
                },
            );

            let private_view = cx.weak_entity();
            let cors_private_row = setting_switch_tile(
                "settings-ext-ctrl-cors-private",
                rust_i18n::t!("settings.external_controller.cors_private_network").into_owned(),
                self.kernel.ext_ctrl_cors_private_draft,
                false,
                &tokens,
                move |enabled, _, cx| {
                    let _ = private_view.update(cx, |this, cx| {
                        this.set_external_controller_cors_private_draft(enabled, cx);
                    });
                },
            );

            let listen_addr_field = editorial_text_field(
                "settings-ext-ctrl-listen-addr",
                rust_i18n::t!("settings.external_controller.listen_addr_label").into_owned(),
                &inputs.ext_ctrl_listen_addr,
                &tokens,
            );

            // Zero permanent supporting_text prose; validation errors surface
            // cleanly via the conditional error banner only when invalid.
            let secret_field = editorial_secure_field(
                "settings-ext-ctrl-secret",
                rust_i18n::t!("settings.external_controller.secret_label").into_owned(),
                &inputs.ext_ctrl_secret,
                &tokens,
            )
            .invalid(self.kernel.ext_ctrl_error.is_some());

            let gen_view = cx.weak_entity();
            let gen_secret_btn = Button::tonal(
                "settings-ext-ctrl-generate-secret",
                rust_i18n::t!("settings.external_controller.generate_secret_btn").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::KEY))
            .on_activate(move |window, cx| {
                let _ = gen_view.update(cx, |this, cx| {
                    this.generate_external_controller_secret(window, cx);
                });
            });

            let cors_origins_field = editorial_text_field(
                "settings-ext-ctrl-cors-origins",
                rust_i18n::t!("settings.external_controller.cors_origins_label").into_owned(),
                &inputs.ext_ctrl_cors_origins,
                &tokens,
            );

            let apply_view = cx.weak_entity();
            let ext_busy = self.kernel.ext_ctrl_saving;
            let apply_btn = Button::filled(
                "settings-ext-ctrl-apply",
                rust_i18n::t!("settings.external_controller.apply").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::CHECK))
            .loading(ext_busy)
            .on_activate(move |window, cx| {
                let _ = apply_view.update(cx, |this, cx| {
                    this.apply_external_controller_form(window, cx);
                });
            });

            let mut action_content = div().w_full().flex().flex_col();
            if let Some(err) = self.kernel.ext_ctrl_error.as_ref() {
                action_content = action_content.child(
                    div().pb(px(10.0)).child(
                        tonal_banner("settings-ext-ctrl-error", err.clone(), SemanticTone::Danger)
                            .icon(symbol_icon(Symbol::ERROR)),
                    ),
                );
            }
            action_content = action_content.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(apply_btn),
            );

            let revealed_list = ListSection::segmented("settings-ext-ctrl-form-list")
                .item(self.target_switch(Field::Controller, enable_row))
                .item(setting_control_item(
                    "settings-panel-row",
                    rust_i18n::t!("settings.panel.title").into_owned(),
                    self.target(Field::Panel, self.panel_button(cx)),
                    &tokens,
                ))
                .item(self.target_switch(Field::CorsPrivate, cors_private_row))
                .item(setting_content_item(
                    "settings-ext-ctrl-network-row",
                    rust_i18n::t!("settings.external_controller.listen_addr_label").into_owned(),
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(12.0))
                        .child(
                            div()
                                .w(px(220.0))
                                .max_w_full()
                                .child(self.target(Field::ControllerAddress, listen_addr_field)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(220.0))
                                .child(self.target(Field::Cors, cors_origins_field)),
                        ),
                    &tokens,
                ))
                .item(setting_content_item(
                    "settings-ext-ctrl-secret-row",
                    rust_i18n::t!("settings.external_controller.secret_label").into_owned(),
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(240.0))
                                .child(self.target(Field::ControllerSecret, secret_field)),
                        )
                        .child(gen_secret_btn),
                    &tokens,
                ))
                .item(setting_content_item(
                    "settings-ext-ctrl-actions-row",
                    rust_i18n::t!("settings.external_controller.apply").into_owned(),
                    action_content,
                    &tokens,
                ));

            collapsible = collapsible.content(revealed_list);
        }

        div()
            .id("settings-ext-ctrl-card")
            .w_full()
            .child(collapsible)
    }
}
