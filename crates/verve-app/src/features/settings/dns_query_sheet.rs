//! Scoped right-hand side sheet for querying the running kernel's DNS resolver
//! (`GET /dns/query`) and flushing FakeIP / DNS caches (`POST /cache/fakeip/flush`,
//! `POST /cache/dns/flush`).

use gpui::{
    AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, Styled, Subscription, Window, div, prelude::FluentBuilder, px,
};
use gpui_material::{
    Banner, Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ControlSize, SemanticTone,
    TextField, TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::DnsQueryResult;
use verve_ui_kit::{
    EmptyState, SheetBody, SheetFooter, mono_font_family, segmented_group, theme_tokens,
};

use crate::bridge::CommandDispatcher;
use crate::shell::nav::symbol_icon;

/// Supported DNS resource record types selectable in [`DnsQuerySheet`].
pub const DNS_RECORD_TYPES: &[&str] = &["A", "AAAA", "CNAME", "TXT", "MX", "HTTPS"];

/// Scoped `640px` right-hand side sheet providing DNS Query and FakeIP / DNS Cache Flush tools.
pub struct DnsQuerySheet {
    commands: CommandDispatcher,
    domain_input: Entity<TextFieldState>,
    record_type: SharedString,
    querying: bool,
    flushing_fakeip: bool,
    flushing_dns: bool,
    last_queried: Option<(String, String)>,
    result: Option<DnsQueryResult>,
    error_message: Option<String>,
    _sub: Subscription,
}

impl DnsQuerySheet {
    /// Creates a new [`DnsQuerySheet`] ready for interactive DNS lookup and cache management.
    pub fn new(commands: CommandDispatcher, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let domain_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .placeholder(rust_i18n::t!("settings.dns.query.domain_placeholder").into_owned())
        });

        let sub = cx.subscribe_in(
            &domain_input,
            window,
            |this, _, ev: &TextFieldEvent, window, cx| match ev {
                TextFieldEvent::Change => {
                    if this.error_message.is_some() {
                        this.error_message = None;
                        cx.notify();
                    }
                }
                TextFieldEvent::PressEnter { .. } => {
                    this.query_now(window, cx);
                }
                _ => {}
            },
        );

        Self {
            commands,
            domain_input,
            record_type: SharedString::from("A"),
            querying: false,
            flushing_fakeip: false,
            flushing_dns: false,
            last_queried: None,
            result: None,
            error_message: None,
            _sub: sub,
        }
    }

    /// Sets the domain input programmatically (used by tests).
    pub fn set_domain(
        &mut self,
        domain: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = domain.into();
        self.domain_input.update(cx, |state, cx| {
            state.set_value(value, window, cx);
        });
        self.error_message = None;
        cx.notify();
    }

    /// Selects the active DNS record type (`"A"`, `"AAAA"`, `"CNAME"`, `"TXT"`, `"MX"`, `"HTTPS"`).
    pub fn set_record_type(
        &mut self,
        record_type: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let next = record_type.into();
        if self.record_type != next {
            self.record_type = next;
            cx.notify();
        }
    }

    /// Returns the currently selected DNS record type.
    #[must_use]
    pub fn record_type(&self) -> &str {
        self.record_type.as_ref()
    }

    /// Returns the latest structured [`DnsQueryResult`], if a query succeeded.
    #[must_use]
    pub fn result(&self) -> Option<&DnsQueryResult> {
        self.result.as_ref()
    }

    /// Returns the latest inline error message, if any.
    #[must_use]
    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    /// Returns `true` while a DNS query is in flight.
    #[must_use]
    pub const fn is_querying(&self) -> bool {
        self.querying
    }

    /// Returns `true` while a FakeIP cache flush is in flight.
    #[must_use]
    pub const fn is_flushing_fakeip(&self) -> bool {
        self.flushing_fakeip
    }

    /// Returns `true` while a DNS cache flush is in flight.
    #[must_use]
    pub const fn is_flushing_dns(&self) -> bool {
        self.flushing_dns
    }

    /// Executes a DNS query against the running kernel with an in-flight busy guard.
    pub fn query_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.querying {
            return;
        }
        let domain = self.domain_input.read(cx).value().trim().to_owned();
        if domain.is_empty() {
            self.error_message =
                Some(rust_i18n::t!("settings.dns.query.domain_required").into_owned());
            cx.notify();
            return;
        }

        let record_type = self.record_type.to_string();
        self.querying = true;
        self.error_message = None;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        let queried_domain = domain.clone();
        let queried_type = record_type.clone();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_query_dns(domain, record_type).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.querying = false;
                        match res {
                            Ok(result) => {
                                this.last_queried = Some((queried_domain, queried_type));
                                this.result = Some(result);
                                this.error_message = None;
                            }
                            Err(err) => {
                                this.error_message = Some(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    /// Flushes the kernel's FakeIP address mapping cache and emits a snackbar notification.
    pub fn flush_fakeip_cache(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.flushing_fakeip {
            return;
        }
        self.flushing_fakeip = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_flush_fakeip_cache().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.flushing_fakeip = false;
                        match res {
                            Ok(()) => {
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.dns.query.flush_fakeip_success")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.commands.notify_error(
                                    rust_i18n::t!(
                                        "settings.dns.query.flush_fakeip_failed",
                                        error = err.to_string()
                                    )
                                    .into_owned(),
                                );
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    /// Flushes the kernel's DNS response cache and emits a snackbar notification.
    pub fn flush_dns_cache(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.flushing_dns {
            return;
        }
        self.flushing_dns = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_flush_dns_cache().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.flushing_dns = false;
                        match res {
                            Ok(()) => {
                                this.commands.notify_info(
                                    rust_i18n::t!("settings.dns.query.flush_dns_success")
                                        .into_owned(),
                                );
                            }
                            Err(err) => {
                                this.commands.notify_error(
                                    rust_i18n::t!(
                                        "settings.dns.query.flush_dns_failed",
                                        error = err.to_string()
                                    )
                                    .into_owned(),
                                );
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    fn render_results(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let tokens = theme_tokens(cx);
        let mono = mono_font_family(cx);

        let Some(result) = self.result.as_ref() else {
            return EmptyState::new(
                rust_i18n::t!("settings.dns.query.empty_title").into_owned(),
                rust_i18n::t!("settings.dns.query.empty_desc").into_owned(),
            )
            .into_any_element();
        };

        let status_label = result.status_label();
        let status_is_ok = result.status == 0;
        let (status_bg, status_fg) = if status_is_ok {
            (tokens.primary_container, tokens.on_primary_container)
        } else {
            (tokens.error_container, tokens.on_error_container)
        };

        let query_summary = self
            .last_queried
            .as_ref()
            .map(|(domain, rr)| format!("{domain} ({rr})"))
            .unwrap_or_default();

        let header = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .bg(status_bg)
                            .text_color(status_fg)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .font_family(mono.clone())
                            .child(format!("{status_label} ({})", result.status)),
                    )
                    .when(!query_summary.is_empty(), |el| {
                        el.child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(tokens.on_surface)
                                .font_family(mono.clone())
                                .child(query_summary),
                        )
                    }),
            )
            .child(
                div().text_xs().text_color(tokens.on_surface_variant).child(
                    rust_i18n::t!(
                        "settings.dns.query.answer_count",
                        count = result.answers.len()
                    )
                    .into_owned(),
                ),
            );

        let comment_row = result.comment.as_ref().map(|comment| {
            div()
                .w_full()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(tokens.surface_container)
                .text_xs()
                .text_color(tokens.on_surface_variant)
                .child(comment.clone())
        });

        let body: gpui::AnyElement =
            if result.answers.is_empty() {
                EmptyState::new(
                    rust_i18n::t!("settings.dns.query.no_answers_title").into_owned(),
                    rust_i18n::t!("settings.dns.query.no_answers_desc").into_owned(),
                )
                .into_any_element()
            } else {
                let mut table =
                    div()
                        .id("dns-query-answers-table")
                        .w_full()
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(tokens.outline_variant)
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .w_full()
                                .px(px(12.0))
                                .py(px(8.0))
                                .bg(tokens.surface_container)
                                .border_b_1()
                                .border_color(tokens.outline_variant)
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.0))
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(tokens.on_surface_variant)
                                .child(div().w(px(160.0)).flex_none().child(
                                    rust_i18n::t!("settings.dns.query.col_name").into_owned(),
                                ))
                                .child(div().w(px(64.0)).flex_none().child(
                                    rust_i18n::t!("settings.dns.query.col_type").into_owned(),
                                ))
                                .child(div().w(px(64.0)).flex_none().child(
                                    rust_i18n::t!("settings.dns.query.col_ttl").into_owned(),
                                ))
                                .child(div().flex_1().min_w_0().child(
                                    rust_i18n::t!("settings.dns.query.col_data").into_owned(),
                                )),
                        );

                for (idx, answer) in result.answers.iter().enumerate() {
                    let row = div()
                        .id(("dns-query-answer-row", idx))
                        .w_full()
                        .px(px(12.0))
                        .py(px(8.0))
                        .when(idx > 0, |el| {
                            el.border_t_1().border_color(tokens.outline_variant)
                        })
                        .bg(if idx % 2 == 1 {
                            tokens.surface_container_low
                        } else {
                            tokens.surface
                        })
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(10.0))
                        .text_xs()
                        .font_family(mono.clone())
                        .child(
                            div()
                                .w(px(160.0))
                                .flex_none()
                                .text_color(tokens.on_surface)
                                .overflow_hidden()
                                .child(answer.name.clone()),
                        )
                        .child(
                            div()
                                .w(px(64.0))
                                .flex_none()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(tokens.primary)
                                .child(answer.record_type_label().into_owned()),
                        )
                        .child(
                            div()
                                .w(px(64.0))
                                .flex_none()
                                .text_color(tokens.on_surface_variant)
                                .child(format!("{}s", answer.ttl)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(tokens.on_surface)
                                .child(answer.data.clone()),
                        );
                    table = table.child(row);
                }

                table.into_any_element()
            };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(header)
            .children(comment_row)
            .child(body)
            .into_any_element()
    }
}

impl Render for DnsQuerySheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);

        let domain_field = TextField::outlined(
            "dns-query-domain-input",
            rust_i18n::t!("settings.dns.query.domain_label").into_owned(),
            &self.domain_input,
        );

        let query_view = cx.weak_entity();
        let query_btn = Button::filled(
            "dns-query-submit",
            rust_i18n::t!("settings.dns.query.query_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::SEARCH))
        .loading(self.querying)
        .on_activate(move |window, cx| {
            let _ = query_view.update(cx, |this, cx| {
                this.query_now(window, cx);
            });
        });

        let type_view = cx.weak_entity();
        let type_selector = segmented_group(
            ButtonGroup::connected(
                "dns-query-rr-type",
                rust_i18n::t!("settings.dns.query.type_label").into_owned(),
                DNS_RECORD_TYPES
                    .iter()
                    .map(|rr| ButtonGroupItem::new(*rr, *rr)),
            )
            .size(ControlSize::Small)
            .selection(
                ButtonGroupSelection::SingleRequired,
                [self.record_type.clone()],
            )
            .on_change(move |selected, _, cx| {
                if let Some(first) = selected.first().cloned() {
                    let _ = type_view.update(cx, |this, cx| {
                        this.set_record_type(first, cx);
                    });
                }
            }),
        );

        let flush_fakeip_view = cx.weak_entity();
        let flush_fakeip_btn = Button::outlined(
            "dns-query-flush-fakeip",
            rust_i18n::t!("settings.dns.query.flush_fakeip_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::DELETE))
        .loading(self.flushing_fakeip)
        .on_activate(move |window, cx| {
            let _ = flush_fakeip_view.update(cx, |this, cx| {
                this.flush_fakeip_cache(window, cx);
            });
        });

        let flush_dns_view = cx.weak_entity();
        let flush_dns_btn = Button::outlined(
            "dns-query-flush-dns",
            rust_i18n::t!("settings.dns.query.flush_dns_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::DELETE))
        .loading(self.flushing_dns)
        .on_activate(move |window, cx| {
            let _ = flush_dns_view.update(cx, |this, cx| {
                this.flush_dns_cache(window, cx);
            });
        });

        let error_banner = self
            .error_message
            .as_ref()
            .map(|msg| Banner::new("dns-query-error", msg.clone()).tone(SemanticTone::Danger));

        div()
            .id("dns-query-sheet")
            .size_full()
            .flex()
            .flex_col()
            .child(
                SheetBody::new()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_row()
                                    .items_end()
                                    .gap(px(10.0))
                                    .child(div().flex_1().min_w_0().child(domain_field))
                                    .child(query_btn),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(tokens.on_surface_variant)
                                            .child(
                                                rust_i18n::t!("settings.dns.query.type_label")
                                                    .into_owned(),
                                            ),
                                    )
                                    .child(type_selector),
                            ),
                    )
                    .children(error_banner)
                    .child(self.render_results(cx)),
            )
            .child(
                SheetFooter::new()
                    .child(flush_fakeip_btn)
                    .child(flush_dns_btn),
            )
    }
}
