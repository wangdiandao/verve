//! Scoped floating `440px` right-hand side sheet displaying full structured metadata for a
//! connection using Concept C [`SegmentedGroup`] containment and tonal route-chain pills.

use gpui::{
    App, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_material::theme::ColorRole;
use gpui_material::{Button, ButtonVariant, ControlSize, Scrollbar, SemanticTone, Text};
use gpui_material_symbols::Symbol;
use verve_core::kernel::ConnectionInfo;
use verve_ui_kit::{
    SegmentedGroup, SegmentedRow, SheetBody, SheetFooter, ThemeTokens, TonalPill, TonalPillTone,
    format_bytes, format_elapsed_compact, format_throughput_bps, format_unix_time_hms_ms,
    mono_font_family, theme_tokens,
};

use crate::bridge::{CommandDispatcher, UiStore};
use crate::shell::nav::symbol_icon;
use crate::shell::{ShellHandle, SideSheetSpec};

use super::model::{connection_elapsed_secs, current_unix_ms, format_matched_rule};
use super::quick_rule_sheet::{QuickRuleSheet, open_quick_rule_sheet};

const DETAIL_SHEET_WIDTH_PX: f32 = 440.0;

/// Opens the scoped [`ConnectionDetailSheet`] (`440px`) in `shell`.
///
/// When `closed_unix_ms` is `Some(ts)`, the sheet renders in read-only closed-history mode,
/// displaying the close timestamp and hiding the Close Connection action.
pub(crate) fn open_connection_detail_sheet(
    conn: ConnectionInfo,
    closed_unix_ms: Option<u64>,
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ConnectionDetailSheet> {
    let title = rust_i18n::t!("activity.connections.detail_title").into_owned();
    let sheet_shell = shell.clone();
    let sheet = cx.new(|_| {
        ConnectionDetailSheet::new_with_closed(conn, closed_unix_ms, store, commands, sheet_shell)
    });
    shell.open_sheet(
        SideSheetSpec::new(title, sheet.clone().into()).width(px(DETAIL_SHEET_WIDTH_PX)),
        window,
        cx,
    );
    sheet
}

/// Scoped `440px` right-hand side sheet displaying full structured metadata for a connection.
pub struct ConnectionDetailSheet {
    connection: ConnectionInfo,
    closed_unix_ms: Option<u64>,
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    scroll: ScrollHandle,
}

impl ConnectionDetailSheet {
    /// Creates a new [`ConnectionDetailSheet`] inspecting an active `connection`.
    pub fn new(
        connection: ConnectionInfo,
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
    ) -> Self {
        Self::new_with_closed(connection, None, store, commands, shell)
    }

    /// Creates a new [`ConnectionDetailSheet`] inspecting `connection`, optionally in read-only
    /// closed-history mode when `closed_unix_ms` is `Some(...)`.
    pub fn new_with_closed(
        connection: ConnectionInfo,
        closed_unix_ms: Option<u64>,
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
    ) -> Self {
        Self {
            connection,
            closed_unix_ms,
            store,
            commands,
            shell,
            scroll: ScrollHandle::new(),
        }
    }

    /// Returns the inspected [`ConnectionInfo`].
    pub fn connection(&self) -> &ConnectionInfo {
        &self.connection
    }

    /// Returns the close timestamp in Unix milliseconds when inspecting a closed connection.
    pub fn closed_unix_ms(&self) -> Option<u64> {
        self.closed_unix_ms
    }

    /// Returns `true` when this detail sheet inspects a read-only closed connection history record.
    pub fn is_read_only(&self) -> bool {
        self.closed_unix_ms.is_some()
    }

    /// Transitions the active side sheet into [`QuickRuleSheet`] pre-filled from this connection.
    pub fn open_quick_rule(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<QuickRuleSheet> {
        open_quick_rule_sheet(
            self.connection.clone(),
            self.store.clone(),
            self.commands.clone(),
            self.shell.clone(),
            window,
            cx,
        )
    }

    /// Dispatches `close_connection(Some(id))` and closes the side sheet.
    pub fn close_connection(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.commands
            .close_connection(Some(self.connection.id.clone()));
        self.shell.close_sheet(window, cx);
    }
}

fn detail_section_label(title: String) -> impl IntoElement {
    div().px(px(4.0)).child(
        Text::title_small(title)
            .emphasized(true)
            .color(ColorRole::Primary),
    )
}

fn detail_kv_row(
    label: String,
    value: String,
    mono: Option<&SharedString>,
    _tokens: &ThemeTokens,
) -> SegmentedRow {
    let value_el = if let Some(font) = mono {
        div()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .child(
                Text::body_small(value)
                    .emphasized(true)
                    .font_family(font.clone())
                    .wrap()
                    .color(ColorRole::OnSurface),
            )
            .into_any_element()
    } else {
        div()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .child(
                Text::body_medium(value)
                    .emphasized(true)
                    .wrap()
                    .color(ColorRole::OnSurface),
            )
            .into_any_element()
    };

    SegmentedRow::new()
        .padding_x(px(16.0))
        .padding_y(px(12.0))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(Text::label_medium(label).color(ColorRole::OnSurfaceVariant))
                .child(value_el),
        )
}

impl Render for ConnectionDetailSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let mono_font = mono_font_family(cx);
        let conn = &self.connection;
        let now_ms = current_unix_ms();

        let source_endpoint = match (
            conn.source_ip.trim().is_empty(),
            conn.source_port.trim().is_empty(),
        ) {
            (true, _) => "--".to_owned(),
            (false, true) => conn.source_ip.trim().to_owned(),
            (false, false) => format!("{}:{}", conn.source_ip.trim(), conn.source_port.trim()),
        };

        let dest_endpoint = match (
            conn.destination_ip
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            conn.destination_port,
        ) {
            (Some(ip), Some(port)) => format!("{ip}:{port}"),
            (Some(ip), None) => ip.to_owned(),
            (None, Some(port)) => format!(":{port}"),
            (None, None) => "--".to_owned(),
        };

        let network_type = if conn.conn_type.trim().is_empty() {
            conn.network.to_ascii_uppercase()
        } else {
            format!("{} · {}", conn.network.to_ascii_uppercase(), conn.conn_type)
        };

        let mut identity_group = SegmentedGroup::new().row(detail_kv_row(
            rust_i18n::t!("activity.connections.detail_host").into_owned(),
            if conn.host.trim().is_empty() {
                "--".to_owned()
            } else {
                conn.host.clone()
            },
            Some(&mono_font),
            &tokens,
        ));

        if !conn.sniff_host.trim().is_empty() {
            identity_group = identity_group.row(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_sniff_host").into_owned(),
                conn.sniff_host.clone(),
                Some(&mono_font),
                &tokens,
            ));
        }

        identity_group = identity_group
            .row(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_network").into_owned(),
                network_type,
                None,
                &tokens,
            ))
            .row(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_source").into_owned(),
                source_endpoint,
                Some(&mono_font),
                &tokens,
            ))
            .row(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_destination").into_owned(),
                dest_endpoint,
                Some(&mono_font),
                &tokens,
            ));

        let identity_section = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(detail_section_label(
                rust_i18n::t!("activity.connections.detail_section_identity").into_owned(),
            ))
            .child(identity_group);

        let mut chain_pills = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        if conn.chains.is_empty() {
            chain_pills =
                chain_pills.child(Text::body_medium("--").color(ColorRole::OnSurfaceVariant));
        } else {
            let last_idx = conn.chains.len().saturating_sub(1);
            for (i, hop) in conn.chains.iter().enumerate() {
                if i > 0 {
                    chain_pills = chain_pills.child(
                        Text::label_medium("→")
                            .emphasized(true)
                            .color(ColorRole::OnSurfaceVariant),
                    );
                }
                let tone = if i == last_idx {
                    TonalPillTone::Primary
                } else {
                    TonalPillTone::Secondary
                };
                chain_pills = chain_pills.child(TonalPill::new(hop.clone()).tone(tone));
            }
        }

        let chain_row = SegmentedRow::new()
            .padding_x(px(16.0))
            .padding_y(px(12.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        Text::label_medium(
                            rust_i18n::t!("activity.connections.detail_chain").into_owned(),
                        )
                        .color(ColorRole::OnSurfaceVariant),
                    )
                    .child(chain_pills),
            );

        let matched_rule = format_matched_rule(conn);
        let rule_row = SegmentedRow::new()
            .padding_x(px(16.0))
            .padding_y(px(12.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        Text::label_medium(
                            rust_i18n::t!("activity.connections.detail_rule").into_owned(),
                        )
                        .color(ColorRole::OnSurfaceVariant),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .child(TonalPill::new(matched_rule).tone(TonalPillTone::Primary)),
                    ),
            );

        let mut routing_group =
            SegmentedGroup::new()
                .row(chain_row)
                .row(rule_row)
                .row(detail_kv_row(
                    rust_i18n::t!("activity.connections.detail_process").into_owned(),
                    if conn.process.trim().is_empty() {
                        "--".to_owned()
                    } else {
                        conn.process.clone()
                    },
                    None,
                    &tokens,
                ));

        if !conn.process_path.trim().is_empty() {
            routing_group = routing_group.row(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_process_path").into_owned(),
                conn.process_path.clone(),
                Some(&mono_font),
                &tokens,
            ));
        }

        let routing_section = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(detail_section_label(
                rust_i18n::t!("activity.connections.detail_section_routing").into_owned(),
            ))
            .child(routing_group);

        let end_ms = self.closed_unix_ms.unwrap_or(now_ms);
        let mut traffic_group = SegmentedGroup::new()
            .row(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_rate").into_owned(),
                format!(
                    "↓ {} · ↑ {}",
                    format_throughput_bps(conn.download_bps),
                    format_throughput_bps(conn.upload_bps)
                ),
                Some(&mono_font),
                &tokens,
            ))
            .row(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_total").into_owned(),
                format!(
                    "↓ {} · ↑ {}",
                    format_bytes(conn.download_bytes),
                    format_bytes(conn.upload_bytes)
                ),
                Some(&mono_font),
                &tokens,
            ))
            .row(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_started").into_owned(),
                format_unix_time_hms_ms(conn.start_unix_ms as i64),
                Some(&mono_font),
                &tokens,
            ));

        if let Some(closed_ms) = self.closed_unix_ms {
            traffic_group = traffic_group.row(detail_kv_row(
                rust_i18n::t!("activity.connections.detail_closed_at").into_owned(),
                format_unix_time_hms_ms(closed_ms as i64),
                Some(&mono_font),
                &tokens,
            ));
        }

        traffic_group = traffic_group.row(detail_kv_row(
            rust_i18n::t!("activity.connections.detail_duration").into_owned(),
            format_elapsed_compact(connection_elapsed_secs(conn, end_ms)),
            Some(&mono_font),
            &tokens,
        ));

        let traffic_section = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(detail_section_label(
                rust_i18n::t!("activity.connections.detail_section_traffic").into_owned(),
            ))
            .child(traffic_group);

        let weak_rule = cx.weak_entity();
        let add_rule_btn = Button::new(
            "activity-detail-add-quick-rule",
            rust_i18n::t!("activity.connections.detail_add_rule").into_owned(),
        )
        .size(ControlSize::Small)
        .variant(ButtonVariant::Filled)
        .leading_icon(symbol_icon(Symbol::ADD_CIRCLE))
        .on_activate(move |window, cx| {
            let _ = weak_rule.update(cx, |this, cx| {
                this.open_quick_rule(window, cx);
            });
        });

        let mut footer = SheetFooter::new();
        if !self.is_read_only() {
            let weak_close = cx.weak_entity();
            footer = footer.child(
                Button::new(
                    "activity-detail-close-connection",
                    rust_i18n::t!("activity.connections.detail_close").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::FilledTonal)
                .tone(SemanticTone::Danger)
                .leading_icon(symbol_icon(Symbol::CLOSE))
                .on_activate(move |window, cx| {
                    let _ = weak_close.update(cx, |this, cx| {
                        this.close_connection(window, cx);
                    });
                }),
            );
        }
        footer = footer.child(add_rule_btn);

        div()
            .id("connection-detail-sheet")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("connection-detail-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(
                                SheetBody::new()
                                    .child(identity_section)
                                    .child(routing_section)
                                    .child(traffic_section),
                            ),
                    )
                    .child(Scrollbar::vertical(
                        "connection-detail-scrollbar",
                        &self.scroll,
                    )),
            )
            .child(footer)
    }
}
