//! Scoped right-hand side sheet for editing profile metadata and remote subscription options,
//! styled with Concept C ("Editorial Sanctuary") tonal `SegmentedGroup` fields and progressive
//! disclosure for advanced network options.

use gpui::{
    App, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    Styled, Subscription, Window, div, px,
};
use gpui_material::theme::{ColorRole, CornerShape, LogicalEdges};
use gpui_material::{
    Button, ButtonVariant, ControlSize, Switch, Text, TextField, TextFieldColorOverrides,
    TextFieldColors, TextFieldEvent, TextFieldState, Tooltip,
};
use gpui_material_symbols::Symbol;
pub use verve_core::config::{MAX_SUBSCRIPTION_TIMEOUT_SECS, MIN_SUBSCRIPTION_TIMEOUT_SECS};
use verve_core::config::{ProfileEntry, ProfileSource};
use verve_ui_kit::{
    CollapsibleColors, SegmentedGroup, SegmentedRow, SheetBody, SheetFooter, ThemeTokens,
    editorial_collapsible, theme_tokens,
};

use super::is_valid_subscription_url;
use crate::bridge::CommandDispatcher;
use crate::shell::nav::{symbol_icon, symbol_icon_filled};
use crate::shell::sheet_host::ShellHandle;

/// Validated metadata payload returned by [`parse_profile_meta_form`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedProfileMeta {
    /// Trimmed non-empty profile display name.
    pub name: String,
    /// Validated remote subscription URL (`None` for local profiles).
    pub url: Option<String>,
    /// Optional positive auto-update interval in minutes (`None` disables auto-update).
    pub update_interval_mins: Option<u32>,
    /// Whether remote fetches route through the local Verve proxy.
    pub use_proxy: bool,
    /// Optional custom HTTP `User-Agent` header.
    pub user_agent: Option<String>,
    /// Optional custom HTTP request timeout in seconds (`1..=300`).
    pub timeout_secs: Option<u64>,
    /// Whether TLS certificate verification errors should be ignored for remote fetches.
    pub accept_invalid_certs: bool,
}

/// Validation error returned by [`parse_profile_meta_form`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileMetaFormError {
    /// Profile display name is blank.
    EmptyName,
    /// Subscription URL does not start with `http://` or `https://` or contains whitespace.
    InvalidUrl,
    /// Auto-update interval could not be parsed as an unsigned integer (`u32`).
    InvalidInterval,
    /// Timeout could not be parsed as an integer within `1..=300`.
    InvalidTimeout,
}

impl ProfileMetaFormError {
    /// Returns the localized human-readable error message for this validation error.
    pub fn localized_message(self) -> String {
        match self {
            Self::EmptyName => rust_i18n::t!("profiles.meta_sheet.error_empty_name").into_owned(),
            Self::InvalidUrl => rust_i18n::t!("profiles.meta_sheet.error_invalid_url").into_owned(),
            Self::InvalidInterval => {
                rust_i18n::t!("profiles.meta_sheet.error_invalid_interval").into_owned()
            }
            Self::InvalidTimeout => {
                rust_i18n::t!("profiles.meta_sheet.error_invalid_timeout").into_owned()
            }
        }
    }
}

/// Validates and parses profile metadata form inputs into [`ParsedProfileMeta`].
#[allow(clippy::too_many_arguments)]
pub fn parse_profile_meta_form(
    is_remote: bool,
    name: &str,
    url: &str,
    interval_mins: &str,
    use_proxy: bool,
    user_agent: &str,
    timeout_secs: &str,
    accept_invalid_certs: bool,
) -> Result<ParsedProfileMeta, ProfileMetaFormError> {
    let trimmed_name = name.trim().to_owned();
    if trimmed_name.is_empty() {
        return Err(ProfileMetaFormError::EmptyName);
    }

    if !is_remote {
        return Ok(ParsedProfileMeta {
            name: trimmed_name,
            url: None,
            update_interval_mins: None,
            use_proxy: false,
            user_agent: None,
            timeout_secs: None,
            accept_invalid_certs: false,
        });
    }

    let trimmed_url = url.trim();
    if !is_valid_subscription_url(trimmed_url) {
        return Err(ProfileMetaFormError::InvalidUrl);
    }

    let interval_trimmed = interval_mins.trim();
    let parsed_interval = if interval_trimmed.is_empty() {
        None
    } else {
        let mins = interval_trimmed
            .parse::<u32>()
            .map_err(|_| ProfileMetaFormError::InvalidInterval)?;
        (mins > 0).then_some(mins)
    };

    let parsed_ua = {
        let trimmed = user_agent.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };

    let timeout_trimmed = timeout_secs.trim();
    let parsed_timeout = if timeout_trimmed.is_empty() {
        None
    } else {
        let secs = timeout_trimmed
            .parse::<u64>()
            .map_err(|_| ProfileMetaFormError::InvalidTimeout)?;
        if !(MIN_SUBSCRIPTION_TIMEOUT_SECS..=MAX_SUBSCRIPTION_TIMEOUT_SECS).contains(&secs) {
            return Err(ProfileMetaFormError::InvalidTimeout);
        }
        Some(secs)
    };

    Ok(ParsedProfileMeta {
        name: trimmed_name,
        url: Some(trimmed_url.to_owned()),
        update_interval_mins: parsed_interval,
        use_proxy,
        user_agent: parsed_ua,
        timeout_secs: parsed_timeout,
        accept_invalid_certs,
    })
}

fn tonal_field_colors(tokens: &ThemeTokens) -> TextFieldColors {
    TextFieldColors {
        unfocused: TextFieldColorOverrides {
            container: Some(tokens.surface_container_high),
            indicator: Some(gpui::transparent_black()),
            ..Default::default()
        },
        focused: TextFieldColorOverrides {
            container: Some(tokens.surface_container_highest),
            indicator: Some(gpui::transparent_black()),
            ..Default::default()
        },
        invalid: TextFieldColorOverrides {
            container: Some(tokens.error_container),
            indicator: Some(gpui::transparent_black()),
            ..Default::default()
        },
        disabled: TextFieldColorOverrides {
            container: Some(tokens.surface_container),
            indicator: Some(gpui::transparent_black()),
            ..Default::default()
        },
        hovered_indicator: Some(gpui::transparent_black()),
    }
}

fn labeled_field_row(
    id: &'static str,
    label: String,
    state: &Entity<TextFieldState>,
    required: bool,
    colors: TextFieldColors,
) -> SegmentedRow {
    let mut field = TextField::filled(id, label.clone(), state)
        .show_label(false)
        .shape(CornerShape::Radii([14.0; 4]))
        .indicator_width(px(0.0), px(0.0))
        .min_height(px(42.0))
        .colors(colors)
        .clearable(true);
    if required {
        field = field.required(true);
    }
    SegmentedRow::new()
        .padding_x(px(16.0))
        .padding_y(px(12.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    Text::label_medium(label)
                        .emphasized(true)
                        .color(ColorRole::OnSurfaceVariant),
                )
                .child(field),
        )
}

/// Scoped right-hand side sheet for editing a registered profile's metadata and HTTP options.
pub struct ProfileMetaSheet {
    profile_id: String,
    is_remote: bool,
    commands: CommandDispatcher,
    shell: ShellHandle,
    name_input: Entity<TextFieldState>,
    url_input: Entity<TextFieldState>,
    interval_input: Entity<TextFieldState>,
    use_proxy: bool,
    accept_invalid_certs: bool,
    advanced_expanded: bool,
    user_agent_input: Entity<TextFieldState>,
    timeout_input: Entity<TextFieldState>,
    initial_name: String,
    initial_url: String,
    initial_interval: String,
    initial_use_proxy: bool,
    initial_accept_invalid_certs: bool,
    initial_user_agent: String,
    initial_timeout: String,
    saving: bool,
    error_message: Option<String>,
    _subs: Vec<Subscription>,
}

impl ProfileMetaSheet {
    /// Creates a [`ProfileMetaSheet`] pre-populated with `entry`.
    pub fn new(
        entry: ProfileEntry,
        commands: CommandDispatcher,
        shell: ShellHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (
            is_remote,
            init_url,
            init_interval,
            init_use_proxy,
            init_accept_invalid_certs,
            init_ua,
            init_timeout,
        ) = match &entry.source {
            ProfileSource::Local => (
                false,
                String::new(),
                String::new(),
                false,
                false,
                String::new(),
                String::new(),
            ),
            ProfileSource::Remote {
                url,
                update_interval_mins,
                use_proxy,
                user_agent,
                timeout_secs,
                accept_invalid_certs,
            } => (
                true,
                url.clone(),
                update_interval_mins
                    .filter(|&m| m > 0)
                    .map(|m| m.to_string())
                    .unwrap_or_default(),
                *use_proxy,
                *accept_invalid_certs,
                user_agent.clone().unwrap_or_default(),
                timeout_secs.map(|s| s.to_string()).unwrap_or_default(),
            ),
        };

        let name_placeholder = rust_i18n::t!("profiles.meta_sheet.name_placeholder").into_owned();
        let url_placeholder = rust_i18n::t!("profiles.meta_sheet.url_placeholder").into_owned();
        let interval_placeholder =
            rust_i18n::t!("profiles.meta_sheet.interval_placeholder").into_owned();
        let ua_placeholder =
            rust_i18n::t!("profiles.meta_sheet.user_agent_placeholder").into_owned();
        let timeout_placeholder =
            rust_i18n::t!("profiles.meta_sheet.timeout_placeholder").into_owned();

        let initial_name = entry.name.clone();
        let name_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .placeholder(name_placeholder)
                .default_value(entry.name)
        });
        let url_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .placeholder(url_placeholder)
                .default_value(init_url.clone())
        });
        let interval_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .placeholder(interval_placeholder)
                .default_value(init_interval.clone())
        });
        let user_agent_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .placeholder(ua_placeholder)
                .default_value(init_ua.clone())
        });
        let timeout_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .placeholder(timeout_placeholder)
                .default_value(init_timeout.clone())
        });

        let mut subs = Vec::new();
        for field in [
            &name_input,
            &url_input,
            &interval_input,
            &user_agent_input,
            &timeout_input,
        ] {
            let sub =
                cx.subscribe_in(
                    field,
                    window,
                    |this, _, ev: &TextFieldEvent, window, cx| match ev {
                        TextFieldEvent::Change => {
                            if this.error_message.take().is_some() {
                                cx.notify();
                            }
                        }
                        TextFieldEvent::PressEnter { .. } => {
                            this.submit(window, cx);
                        }
                        _ => {}
                    },
                );
            subs.push(sub);
        }

        Self {
            profile_id: entry.id,
            is_remote,
            commands,
            shell,
            name_input,
            url_input,
            interval_input,
            use_proxy: init_use_proxy,
            accept_invalid_certs: init_accept_invalid_certs,
            advanced_expanded: false,
            user_agent_input,
            timeout_input,
            initial_name,
            initial_url: init_url,
            initial_interval: init_interval,
            initial_use_proxy: init_use_proxy,
            initial_accept_invalid_certs: init_accept_invalid_certs,
            initial_user_agent: init_ua,
            initial_timeout: init_timeout,
            saving: false,
            error_message: None,
            _subs: subs,
        }
    }

    /// Returns the inline validation or backend error message, if any.
    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    /// Returns `true` while the async save request is in flight.
    pub const fn is_saving(&self) -> bool {
        self.saving
    }

    /// Returns `true` when the user has unsaved edits compared to the initial metadata values.
    pub fn is_dirty(&self, cx: &App) -> bool {
        if self.name_input.read(cx).value().as_ref() != self.initial_name.as_str() {
            return true;
        }
        if !self.is_remote {
            return false;
        }
        self.url_input.read(cx).value().as_ref() != self.initial_url.as_str()
            || self.interval_input.read(cx).value().as_ref() != self.initial_interval.as_str()
            || self.use_proxy != self.initial_use_proxy
            || self.accept_invalid_certs != self.initial_accept_invalid_certs
            || self.user_agent_input.read(cx).value().as_ref() != self.initial_user_agent.as_str()
            || self.timeout_input.read(cx).value().as_ref() != self.initial_timeout.as_str()
    }

    /// Returns `true` when the collapsible Advanced section is expanded.
    pub const fn is_advanced_expanded(&self) -> bool {
        self.advanced_expanded
    }

    /// Expands or collapses the Advanced section.
    pub fn set_advanced_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        if self.advanced_expanded != expanded {
            self.advanced_expanded = expanded;
            cx.notify();
        }
    }

    /// Sets the profile name input programmatically.
    pub fn set_name(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = name.to_owned();
        self.name_input
            .update(cx, |s, cx| s.set_value(value, window, cx));
        self.error_message = None;
        cx.notify();
    }

    /// Sets the remote subscription URL input programmatically.
    pub fn set_url(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = url.to_owned();
        self.url_input
            .update(cx, |s, cx| s.set_value(value, window, cx));
        self.error_message = None;
        cx.notify();
    }

    /// Sets the auto-update interval input programmatically.
    pub fn set_interval(&mut self, mins: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = mins.to_owned();
        self.interval_input
            .update(cx, |s, cx| s.set_value(value, window, cx));
        self.error_message = None;
        cx.notify();
    }

    /// Sets the `use_proxy` toggle programmatically.
    pub fn set_use_proxy(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.use_proxy = enabled;
        self.error_message = None;
        cx.notify();
    }

    /// Returns whether ignoring TLS certificate verification is currently toggled on.
    pub const fn accept_invalid_certs(&self) -> bool {
        self.accept_invalid_certs
    }

    /// Sets the `accept_invalid_certs` toggle programmatically.
    pub fn set_accept_invalid_certs(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.accept_invalid_certs = enabled;
        self.error_message = None;
        cx.notify();
    }

    /// Sets the custom `User-Agent` input programmatically.
    pub fn set_user_agent(&mut self, ua: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = ua.to_owned();
        self.user_agent_input
            .update(cx, |s, cx| s.set_value(value, window, cx));
        self.error_message = None;
        cx.notify();
    }

    /// Sets the request timeout input programmatically.
    pub fn set_timeout(&mut self, secs: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = secs.to_owned();
        self.timeout_input
            .update(cx, |s, cx| s.set_value(value, window, cx));
        self.error_message = None;
        cx.notify();
    }

    /// Validates inputs and dispatches `request_update_profile_meta`.
    ///
    /// Returns `true` when client-side validation passed and the async save started.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.saving {
            return false;
        }
        let name = self.name_input.read(cx).value().to_string();
        let url = self.url_input.read(cx).value().to_string();
        let interval = self.interval_input.read(cx).value().to_string();
        let ua = self.user_agent_input.read(cx).value().to_string();
        let timeout = self.timeout_input.read(cx).value().to_string();

        let parsed = match parse_profile_meta_form(
            self.is_remote,
            &name,
            &url,
            &interval,
            self.use_proxy,
            &ua,
            &timeout,
            self.accept_invalid_certs,
        ) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.error_message = Some(err.localized_message());
                cx.notify();
                return false;
            }
        };

        self.saving = true;
        self.error_message = None;
        cx.notify();

        let profile_id = self.profile_id.clone();
        let commands = self.commands.clone();
        let shell = self.shell.clone();
        let weak = cx.weak_entity();
        let saved_name = parsed.name.clone();

        window
            .spawn(cx, async move |cx| {
                let result = commands
                    .request_update_profile_meta(
                        profile_id,
                        parsed.name,
                        parsed.url,
                        parsed.update_interval_mins,
                        parsed.use_proxy,
                        parsed.user_agent,
                        parsed.timeout_secs,
                        parsed.accept_invalid_certs,
                    )
                    .await;
                let _ = cx.update(|window, cx| match result {
                    Ok(()) => {
                        commands.notify_info(
                            rust_i18n::t!("profiles.meta_sheet.saved_toast", name = saved_name)
                                .into_owned(),
                        );
                        let _ = weak.update(cx, |this, cx| {
                            this.saving = false;
                            cx.notify();
                        });
                        shell.close_sheet(window, cx);
                    }
                    Err(err) => {
                        let _ = weak.update(cx, |this, cx| {
                            this.saving = false;
                            this.error_message = Some(crate::i18n::localize_core_error(&err));
                            cx.notify();
                        });
                    }
                });
            })
            .detach();

        true
    }
}

impl Render for ProfileMetaSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let field_colors = tonal_field_colors(&tokens);

        let mut body = SheetBody::new();

        if let Some(err) = self.error_message.as_ref() {
            body = body.child(
                div()
                    .id("profile-meta-error")
                    .w_full()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(16.0))
                    .bg(tokens.error_container)
                    .text_color(tokens.on_error_container)
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_none()
                            .pt(px(1.0))
                            .text_color(tokens.error)
                            .child(symbol_icon_filled(Symbol::ERROR).size(px(18.0))),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Text::body_small(err.clone())
                                .wrap()
                                .color_override(tokens.on_error_container),
                        ),
                    ),
            );
        }

        let mut primary_group = SegmentedGroup::new().row(labeled_field_row(
            "profile-meta-name",
            rust_i18n::t!("profiles.meta_sheet.name_label").into_owned(),
            &self.name_input,
            true,
            field_colors,
        ));

        if self.is_remote {
            primary_group = primary_group
                .row(labeled_field_row(
                    "profile-meta-url",
                    rust_i18n::t!("profiles.meta_sheet.url_label").into_owned(),
                    &self.url_input,
                    true,
                    field_colors,
                ))
                .row(labeled_field_row(
                    "profile-meta-interval",
                    rust_i18n::t!("profiles.meta_sheet.interval_label").into_owned(),
                    &self.interval_input,
                    false,
                    field_colors,
                ));
        }

        body = body.child(primary_group);

        if self.is_remote {
            let weak_proxy = cx.weak_entity();
            let weak_certs = cx.weak_entity();
            let weak_adv = cx.weak_entity();
            let expanded = self.advanced_expanded;
            let use_proxy_label = rust_i18n::t!("profiles.meta_sheet.use_proxy_label").into_owned();
            let ua_label = rust_i18n::t!("profiles.meta_sheet.user_agent_label").into_owned();
            let timeout_label = rust_i18n::t!("profiles.meta_sheet.timeout_label").into_owned();
            let accept_invalid_certs_label =
                rust_i18n::t!("profiles.meta_sheet.accept_invalid_certs_label").into_owned();
            let accept_invalid_certs_tooltip =
                rust_i18n::t!("profiles.meta_sheet.accept_invalid_certs_tooltip").into_owned();

            let adv_fields = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            Text::body_medium(use_proxy_label.clone()).color(ColorRole::OnSurface),
                        )
                        .child(
                            Switch::new("profile-meta-use-proxy", use_proxy_label, self.use_proxy)
                                .show_label(false)
                                .on_change(move |enabled, _, cx| {
                                    let _ = weak_proxy.update(cx, |this, cx| {
                                        this.set_use_proxy(enabled, cx);
                                    });
                                }),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            Text::label_medium(ua_label.clone())
                                .emphasized(true)
                                .color(ColorRole::OnSurfaceVariant),
                        )
                        .child(
                            TextField::filled(
                                "profile-meta-user-agent",
                                ua_label,
                                &self.user_agent_input,
                            )
                            .show_label(false)
                            .shape(CornerShape::Radii([14.0; 4]))
                            .indicator_width(px(0.0), px(0.0))
                            .min_height(px(42.0))
                            .colors(field_colors)
                            .clearable(true),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            Text::label_medium(timeout_label.clone())
                                .emphasized(true)
                                .color(ColorRole::OnSurfaceVariant),
                        )
                        .child(
                            TextField::filled(
                                "profile-meta-timeout",
                                timeout_label,
                                &self.timeout_input,
                            )
                            .show_label(false)
                            .shape(CornerShape::Radii([14.0; 4]))
                            .indicator_width(px(0.0), px(0.0))
                            .min_height(px(42.0))
                            .colors(field_colors)
                            .clearable(true),
                        ),
                )
                .child(
                    div()
                        .id("profile-meta-accept-invalid-certs-row")
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(Tooltip::plain(
                            "profile-meta-accept-invalid-certs-tip",
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(if self.accept_invalid_certs {
                                            tokens.warning
                                        } else {
                                            tokens.on_surface_variant
                                        })
                                        .child(symbol_icon_filled(Symbol::WARNING).size(px(16.0))),
                                )
                                .child(
                                    Text::body_medium(accept_invalid_certs_label.clone())
                                        .color_override(if self.accept_invalid_certs {
                                            tokens.warning
                                        } else {
                                            tokens.on_surface
                                        }),
                                ),
                            accept_invalid_certs_tooltip,
                        ))
                        .child(
                            Switch::new(
                                "profile-meta-accept-invalid-certs",
                                accept_invalid_certs_label,
                                self.accept_invalid_certs,
                            )
                            .show_label(false)
                            .on_change(move |enabled, _, cx| {
                                let _ = weak_certs.update(cx, |this, cx| {
                                    this.set_accept_invalid_certs(enabled, cx);
                                });
                            }),
                        ),
                );

            body = body.child(
                editorial_collapsible(
                    "profile-meta-advanced",
                    rust_i18n::t!("profiles.meta_sheet.advanced_toggle").into_owned(),
                    expanded,
                )
                .leading(symbol_icon(Symbol::TUNE).size(px(18.0)))
                .content_padding(LogicalEdges::new(0.0, 16.0, 14.0, 16.0))
                .colors(CollapsibleColors {
                    container: Some(tokens.surface_container_low),
                    title: Some(tokens.on_surface),
                    icon: Some(tokens.on_surface_variant),
                    ..Default::default()
                })
                .on_open_change(move |open, _, cx| {
                    let _ = weak_adv.update(cx, |this, cx| {
                        this.set_advanced_expanded(open, cx);
                    });
                })
                .content(adv_fields),
            );
        }

        let cancel_shell = self.shell.clone();
        let weak_submit = cx.weak_entity();
        let save_label = rust_i18n::t!("common.save").into_owned();
        let footer = SheetFooter::new()
            .child(
                Button::new(
                    "profile-meta-cancel-btn",
                    rust_i18n::t!("common.cancel").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::Text)
                .disabled(self.saving)
                .on_activate(move |window, cx| {
                    cancel_shell.request_close_sheet(window, cx);
                }),
            )
            .child(
                Button::new("profile-meta-save-btn", save_label)
                    .size(ControlSize::Small)
                    .variant(ButtonVariant::Filled)
                    .leading_icon(symbol_icon(Symbol::SAVE))
                    .loading(self.saving)
                    .on_activate(move |window, cx| {
                        let _ = weak_submit.update(cx, |this, cx| {
                            this.submit(window, cx);
                        });
                    }),
            );

        div()
            .id("profile-meta-sheet")
            .w_full()
            .child(body.child(footer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_profile_meta_form_handles_local_profiles() {
        let parsed = parse_profile_meta_form(
            false,
            "  Home Local  ",
            "ignored-invalid-url",
            "bad-int",
            true,
            "CustomUA",
            "9999",
            true,
        )
        .expect("local profile ignores remote-only fields");
        assert_eq!(parsed.name, "Home Local");
        assert_eq!(parsed.url, None);
        assert_eq!(parsed.update_interval_mins, None);
        assert!(!parsed.use_proxy);
        assert_eq!(parsed.user_agent, None);
        assert_eq!(parsed.timeout_secs, None);
        assert!(!parsed.accept_invalid_certs);

        assert_eq!(
            parse_profile_meta_form(false, "   ", "", "", false, "", "", false),
            Err(ProfileMetaFormError::EmptyName)
        );
    }

    #[test]
    fn parse_profile_meta_form_validates_remote_fields_and_boundaries() {
        let full = parse_profile_meta_form(
            true,
            " Work Sub ",
            " https://sub.example.com/clash.yaml ",
            "120",
            true,
            " VerveAgent/1.0 ",
            "45",
            true,
        )
        .expect("valid remote meta form");
        assert_eq!(full.name, "Work Sub");
        assert_eq!(
            full.url.as_deref(),
            Some("https://sub.example.com/clash.yaml")
        );
        assert_eq!(full.update_interval_mins, Some(120));
        assert!(full.use_proxy);
        assert_eq!(full.user_agent.as_deref(), Some("VerveAgent/1.0"));
        assert_eq!(full.timeout_secs, Some(45));
        assert!(full.accept_invalid_certs);

        // Empty or "0" interval disables auto-update (`None`); empty optional fields become `None`.
        let zero_interval = parse_profile_meta_form(
            true,
            "Minimal",
            "http://127.0.0.1:8080/sub",
            "0",
            false,
            "   ",
            "",
            false,
        )
        .expect("zero interval disables auto-update");
        assert_eq!(zero_interval.update_interval_mins, None);
        assert_eq!(zero_interval.user_agent, None);
        assert_eq!(zero_interval.timeout_secs, None);
        assert!(!zero_interval.accept_invalid_certs);

        let empty_interval = parse_profile_meta_form(
            true,
            "Minimal",
            "https://example.com/s",
            "",
            false,
            "",
            "300",
            false,
        )
        .expect("boundary timeout 300 succeeds");
        assert_eq!(empty_interval.update_interval_mins, None);
        assert_eq!(empty_interval.timeout_secs, Some(300));
        assert!(!empty_interval.accept_invalid_certs);

        // Invalid cases
        assert_eq!(
            parse_profile_meta_form(true, "Sub", "ftp://bad.example/x", "", false, "", "", false),
            Err(ProfileMetaFormError::InvalidUrl)
        );
        assert_eq!(
            parse_profile_meta_form(
                true,
                "Sub",
                "https://example.com/s",
                "-5",
                false,
                "",
                "",
                false
            ),
            Err(ProfileMetaFormError::InvalidInterval)
        );
        assert_eq!(
            parse_profile_meta_form(
                true,
                "Sub",
                "https://example.com/s",
                "abc",
                false,
                "",
                "",
                false
            ),
            Err(ProfileMetaFormError::InvalidInterval)
        );
        assert_eq!(
            parse_profile_meta_form(
                true,
                "Sub",
                "https://example.com/s",
                "",
                false,
                "",
                "0",
                false
            ),
            Err(ProfileMetaFormError::InvalidTimeout)
        );
        assert_eq!(
            parse_profile_meta_form(
                true,
                "Sub",
                "https://example.com/s",
                "",
                false,
                "",
                "301",
                false
            ),
            Err(ProfileMetaFormError::InvalidTimeout)
        );
        assert_eq!(
            parse_profile_meta_form(
                true,
                "Sub",
                "https://example.com/s",
                "",
                false,
                "",
                "nope",
                false
            ),
            Err(ProfileMetaFormError::InvalidTimeout)
        );
    }
}
