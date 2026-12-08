//! Scoped right-hand side sheet for querying the running kernel's DNS resolver
//! (`GET /dns/query`) and flushing FakeIP / DNS caches (`POST /cache/fakeip/flush`,
//! `POST /cache/dns/flush`).

use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div,
    prelude::FluentBuilder, px,
};
use gpui_material::theme::ColorRole;
use gpui_material::{Button, ControlSize, SemanticTone, Text, TextFieldEvent, TextFieldState};
use gpui_material_symbols::Symbol;
use verve_core::DnsQueryResult;
use verve_ui_kit::{
    EmptyCanvas, ModeButtonGroup, ModeOption, MorphLoader, OverlayScrollbar, SegmentedGroup,
    SegmentedRow, SheetBody, SheetFooter, TonalPill, TonalPillTone, mono_font_family, theme_tokens,
};

use super::{editorial_text_field, tonal_banner};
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
    scroll: ScrollHandle,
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
            scroll: ScrollHandle::new(),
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
        let mono = mono_font_family(cx);

        if self.querying && self.result.is_none() {
            return div()
                .w_full()
                .py(px(48.0))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    MorphLoader::new(
                        "dns-query-center-loader",
                        rust_i18n::t!("settings.dns.query.query_btn").into_owned(),
                    )
                    .size(px(48.0))
                    .contained(true),
                )
                .into_any_element();
        }

        let Some(result) = self.result.as_ref() else {
            return EmptyCanvas::new(rust_i18n::t!("settings.dns.query.empty_title").into_owned())
                .icon(symbol_icon(Symbol::DNS).size(px(28.0)))
                .into_any_element();
        };

        let status_label = result.status_label();
        let status_tone = if result.status == 0 {
            TonalPillTone::Success
        } else {
            TonalPillTone::Error
        };

        let query_summary = self
            .last_queried
            .as_ref()
            .map(|(domain, rr)| format!("{domain} ({rr})"))
            .unwrap_or_default();

        let header = div()
            .w_full()
            .px(px(4.0))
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
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        TonalPill::new(format!("{status_label} ({})", result.status))
                            .tone(status_tone)
                            .leading_dot(true),
                    )
                    .when(!query_summary.is_empty(), |el| {
                        el.child(
                            div().font_family(mono.clone()).child(
                                Text::title_small(query_summary)
                                    .emphasized(true)
                                    .color(ColorRole::OnSurface),
                            ),
                        )
                    }),
            )
            .child(
                TonalPill::new(
                    rust_i18n::t!(
                        "settings.dns.query.answer_count",
                        count = result.answers.len()
                    )
                    .into_owned(),
                )
                .tone(TonalPillTone::Secondary),
            );

        let comment_pill = result
            .comment
            .as_ref()
            .filter(|c| !c.trim().is_empty())
            .map(|comment| TonalPill::new(comment.clone()).tone(TonalPillTone::Neutral));

        let body: gpui::AnyElement = if result.answers.is_empty() {
            EmptyCanvas::new(rust_i18n::t!("settings.dns.query.no_answers_title").into_owned())
                .icon(symbol_icon(Symbol::DNS).size(px(28.0)))
                .into_any_element()
        } else {
            let mut group = SegmentedGroup::new();
            for (idx, answer) in result.answers.iter().enumerate() {
                group = group.row(
                    SegmentedRow::new()
                        .id(("dns-query-answer-row", idx))
                        .padding_y(px(12.0))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .min_w_0()
                                        .child(
                                            TonalPill::new(answer.record_type_label().into_owned())
                                                .tone(TonalPillTone::Primary),
                                        )
                                        .child(
                                            div().font_family(mono.clone()).min_w_0().child(
                                                Text::body_medium(answer.data.clone())
                                                    .emphasized(true)
                                                    .color(ColorRole::OnSurface),
                                            ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div().font_family(mono.clone()).child(
                                                Text::body_small(answer.name.clone())
                                                    .color(ColorRole::OnSurfaceVariant),
                                            ),
                                        )
                                        .child(
                                            TonalPill::new(format!("{}s", answer.ttl))
                                                .tone(TonalPillTone::Neutral),
                                        ),
                                ),
                        ),
                );
            }

            div()
                .id("dns-query-answers-table")
                .w_full()
                .child(group)
                .into_any_element()
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(header)
            .when_some(comment_pill, |el, pill| {
                el.child(div().px(px(4.0)).child(pill))
            })
            .child(body)
            .into_any_element()
    }
}

impl Render for DnsQuerySheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let domain_field = editorial_text_field(
            "dns-query-domain-input",
            rust_i18n::t!("settings.dns.query.domain_label").into_owned(),
            &self.domain_input,
            &tokens,
        );

        let query_view = cx.weak_entity();
        let query_label = rust_i18n::t!("settings.dns.query.query_btn").into_owned();
        let query_busy = self.querying;
        let query_btn = Button::filled("dns-query-submit", query_label.clone())
            .size(ControlSize::Small)
            .leading_icon(if query_busy {
                MorphLoader::new("dns-query-inline-loader", query_label)
                    .size(px(16.0))
                    .color(tokens.on_primary)
                    .into_any_element()
            } else {
                symbol_icon(Symbol::SEARCH).into_any_element()
            })
            .disabled(query_busy)
            .on_activate(move |window, cx| {
                let _ = query_view.update(cx, |this, cx| {
                    this.query_now(window, cx);
                });
            });

        let type_view = cx.weak_entity();
        let type_selector = ModeButtonGroup::new(
            "dns-query-rr-type",
            rust_i18n::t!("settings.dns.query.type_label").into_owned(),
            DNS_RECORD_TYPES.iter().map(|rr| ModeOption::new(*rr, *rr)),
        )
        .size(ControlSize::Small)
        .track_color(Some(tokens.surface_container_high))
        .selected(self.record_type.clone())
        .on_change(move |selected, _, cx| {
            let _ = type_view.update(cx, |this, cx| {
                this.set_record_type(selected, cx);
            });
        });

        let flush_fakeip_view = cx.weak_entity();
        let flush_fakeip_label = rust_i18n::t!("settings.dns.query.flush_fakeip_btn").into_owned();
        let flush_fakeip_busy = self.flushing_fakeip;
        let flush_fakeip_btn = Button::tonal("dns-query-flush-fakeip", flush_fakeip_label.clone())
            .size(ControlSize::Small)
            .leading_icon(if flush_fakeip_busy {
                MorphLoader::new("dns-query-flush-fakeip-loader", flush_fakeip_label)
                    .size(px(16.0))
                    .into_any_element()
            } else {
                symbol_icon(Symbol::DELETE).into_any_element()
            })
            .disabled(flush_fakeip_busy)
            .on_activate(move |window, cx| {
                let _ = flush_fakeip_view.update(cx, |this, cx| {
                    this.flush_fakeip_cache(window, cx);
                });
            });

        let flush_dns_view = cx.weak_entity();
        let flush_dns_label = rust_i18n::t!("settings.dns.query.flush_dns_btn").into_owned();
        let flush_dns_busy = self.flushing_dns;
        let flush_dns_btn = Button::tonal("dns-query-flush-dns", flush_dns_label.clone())
            .size(ControlSize::Small)
            .leading_icon(if flush_dns_busy {
                MorphLoader::new("dns-query-flush-dns-loader", flush_dns_label)
                    .size(px(16.0))
                    .into_any_element()
            } else {
                symbol_icon(Symbol::DELETE).into_any_element()
            })
            .disabled(flush_dns_busy)
            .on_activate(move |window, cx| {
                let _ = flush_dns_view.update(cx, |this, cx| {
                    this.flush_dns_cache(window, cx);
                });
            });

        let error_banner = self.error_message.as_ref().map(|msg| {
            tonal_banner("dns-query-error", msg.clone(), SemanticTone::Danger)
                .icon(symbol_icon(Symbol::ERROR))
        });

        let query_group = SegmentedGroup::new()
            .row(
                SegmentedRow::new().child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(div().flex_1().min_w_0().child(domain_field))
                        .child(query_btn),
                ),
            )
            .row(
                SegmentedRow::new().child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            Text::title_small(
                                rust_i18n::t!("settings.dns.query.type_label").into_owned(),
                            )
                            .emphasized(true)
                            .color(ColorRole::OnSurface),
                        )
                        .child(type_selector),
                ),
            );

        div()
            .id("dns-query-sheet")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("dns-query-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(
                                SheetBody::new()
                                    .child(query_group)
                                    .children(error_banner)
                                    .child(self.render_results(cx)),
                            ),
                    )
                    .child(OverlayScrollbar::vertical(&self.scroll).id("dns-query-scrollbar")),
            )
            .child(
                SheetFooter::new()
                    .child(flush_fakeip_btn)
                    .child(flush_dns_btn),
            )
    }
}
