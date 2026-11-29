//! Scoped right-hand side sheet for editing profile metadata and remote subscription options.

use gpui::{
    AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, ScrollHandle, StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use gpui_material::{
    Banner, Button, ButtonVariant, Divider, SemanticTone, SwitchTile, TextField, TextFieldEvent,
    TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{ProfileEntry, ProfileSource};
use verve_ui_kit::theme_tokens;

use super::is_valid_subscription_url;
use crate::bridge::CommandDispatcher;
use crate::shell::nav::symbol_icon;
use crate::shell::sheet_host::ShellHandle;

/// Minimum allowed remote subscription HTTP request timeout in seconds.
pub const MIN_SUBSCRIPTION_TIMEOUT_SECS: u64 = 1;

/// Maximum allowed remote subscription HTTP request timeout in seconds.
pub const MAX_SUBSCRIPTION_TIMEOUT_SECS: u64 = 300;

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
pub fn parse_profile_meta_form(
    is_remote: bool,
    name: &str,
    url: &str,
    interval_mins: &str,
    use_proxy: bool,
    user_agent: &str,
    timeout_secs: &str,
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
    })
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
    advanced_expanded: bool,
    user_agent_input: Entity<TextFieldState>,
    timeout_input: Entity<TextFieldState>,
    saving: bool,
    error_message: Option<String>,
    scroll: ScrollHandle,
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
        let (is_remote, init_url, init_interval, init_use_proxy, init_ua, init_timeout) =
            match &entry.source {
                ProfileSource::Local => (
                    false,
                    String::new(),
                    String::new(),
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
                } => (
                    true,
                    url.clone(),
                    update_interval_mins
                        .filter(|&m| m > 0)
                        .map(|m| m.to_string())
                        .unwrap_or_default(),
                    *use_proxy,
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

        let name_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .placeholder(name_placeholder)
                .default_value(entry.name)
        });
        let url_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .placeholder(url_placeholder)
                .default_value(init_url)
        });
        let interval_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .placeholder(interval_placeholder)
                .default_value(init_interval)
        });
        let user_agent_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .placeholder(ua_placeholder)
                .default_value(init_ua)
        });
        let timeout_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .placeholder(timeout_placeholder)
                .default_value(init_timeout)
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
            advanced_expanded: false,
            user_agent_input,
            timeout_input,
            saving: false,
            error_message: None,
            scroll: ScrollHandle::new(),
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
                            this.error_message = Some(err.to_string());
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

        let mut body = div()
            .id("profile-meta-sheet")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(16.0));

        if let Some(err) = self.error_message.as_ref() {
            body = body
                .child(Banner::new("profile-meta-error", err.clone()).tone(SemanticTone::Danger));
        }

        body = body.child(
            TextField::outlined(
                "profile-meta-name",
                rust_i18n::t!("profiles.meta_sheet.name_label").into_owned(),
                &self.name_input,
            )
            .clearable(true)
            .required(true),
        );

        if self.is_remote {
            let weak_proxy = cx.weak_entity();
            let weak_adv = cx.weak_entity();
            let expanded = self.advanced_expanded;
            let chevron = if expanded {
                Symbol::EXPAND_MORE
            } else {
                Symbol::CHEVRON_RIGHT
            };

            body = body
                .child(
                    TextField::outlined(
                        "profile-meta-url",
                        rust_i18n::t!("profiles.meta_sheet.url_label").into_owned(),
                        &self.url_input,
                    )
                    .clearable(true)
                    .required(true),
                )
                .child(
                    TextField::outlined(
                        "profile-meta-interval",
                        rust_i18n::t!("profiles.meta_sheet.interval_label").into_owned(),
                        &self.interval_input,
                    )
                    .clearable(true),
                )
                .child(
                    SwitchTile::new(
                        "profile-meta-use-proxy",
                        rust_i18n::t!("profiles.meta_sheet.use_proxy_label").into_owned(),
                        self.use_proxy,
                    )
                    .on_change(move |enabled, _, cx| {
                        let _ = weak_proxy.update(cx, |this, cx| {
                            this.set_use_proxy(enabled, cx);
                        });
                    }),
                )
                .child(Divider::horizontal())
                .child(
                    div()
                        .id("profile-meta-advanced-toggle")
                        .w_full()
                        .px(px(4.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| {
                            let _ = weak_adv.update(cx, |this, cx| {
                                this.set_advanced_expanded(!this.advanced_expanded, cx);
                            });
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(symbol_icon(chevron))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(tokens.on_surface)
                                .child(
                                    rust_i18n::t!("profiles.meta_sheet.advanced_toggle")
                                        .into_owned(),
                                ),
                        ),
                );

            if expanded {
                body = body
                    .child(
                        TextField::outlined(
                            "profile-meta-user-agent",
                            rust_i18n::t!("profiles.meta_sheet.user_agent_label").into_owned(),
                            &self.user_agent_input,
                        )
                        .clearable(true),
                    )
                    .child(
                        TextField::outlined(
                            "profile-meta-timeout",
                            rust_i18n::t!("profiles.meta_sheet.timeout_label").into_owned(),
                            &self.timeout_input,
                        )
                        .clearable(true),
                    );
            }
        }

        let cancel_shell = self.shell.clone();
        let weak_submit = cx.weak_entity();
        let footer = div()
            .w_full()
            .pt(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .child(
                Button::new(
                    "profile-meta-cancel-btn",
                    rust_i18n::t!("common.cancel").into_owned(),
                )
                .variant(ButtonVariant::Outlined)
                .disabled(self.saving)
                .on_activate(move |window, cx| {
                    cancel_shell.close_sheet(window, cx);
                }),
            )
            .child(
                Button::new(
                    "profile-meta-save-btn",
                    rust_i18n::t!("common.save").into_owned(),
                )
                .variant(ButtonVariant::Filled)
                .leading_icon(symbol_icon(Symbol::SAVE))
                .disabled(self.saving)
                .on_activate(move |window, cx| {
                    let _ = weak_submit.update(cx, |this, cx| {
                        this.submit(window, cx);
                    });
                }),
            );

        body.child(footer)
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
        )
        .expect("local profile ignores remote-only fields");
        assert_eq!(parsed.name, "Home Local");
        assert_eq!(parsed.url, None);
        assert_eq!(parsed.update_interval_mins, None);
        assert!(!parsed.use_proxy);
        assert_eq!(parsed.user_agent, None);
        assert_eq!(parsed.timeout_secs, None);

        assert_eq!(
            parse_profile_meta_form(false, "   ", "", "", false, "", ""),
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

        // Empty or "0" interval disables auto-update (`None`); empty optional fields become `None`.
        let zero_interval = parse_profile_meta_form(
            true,
            "Minimal",
            "http://127.0.0.1:8080/sub",
            "0",
            false,
            "   ",
            "",
        )
        .expect("zero interval disables auto-update");
        assert_eq!(zero_interval.update_interval_mins, None);
        assert_eq!(zero_interval.user_agent, None);
        assert_eq!(zero_interval.timeout_secs, None);

        let empty_interval = parse_profile_meta_form(
            true,
            "Minimal",
            "https://example.com/s",
            "",
            false,
            "",
            "300",
        )
        .expect("boundary timeout 300 succeeds");
        assert_eq!(empty_interval.update_interval_mins, None);
        assert_eq!(empty_interval.timeout_secs, Some(300));

        // Invalid cases
        assert_eq!(
            parse_profile_meta_form(true, "Sub", "ftp://bad.example/x", "", false, "", ""),
            Err(ProfileMetaFormError::InvalidUrl)
        );
        assert_eq!(
            parse_profile_meta_form(true, "Sub", "https://example.com/s", "-5", false, "", ""),
            Err(ProfileMetaFormError::InvalidInterval)
        );
        assert_eq!(
            parse_profile_meta_form(true, "Sub", "https://example.com/s", "abc", false, "", ""),
            Err(ProfileMetaFormError::InvalidInterval)
        );
        assert_eq!(
            parse_profile_meta_form(true, "Sub", "https://example.com/s", "", false, "", "0"),
            Err(ProfileMetaFormError::InvalidTimeout)
        );
        assert_eq!(
            parse_profile_meta_form(true, "Sub", "https://example.com/s", "", false, "", "301"),
            Err(ProfileMetaFormError::InvalidTimeout)
        );
        assert_eq!(
            parse_profile_meta_form(true, "Sub", "https://example.com/s", "", false, "", "nope"),
            Err(ProfileMetaFormError::InvalidTimeout)
        );
    }
}
