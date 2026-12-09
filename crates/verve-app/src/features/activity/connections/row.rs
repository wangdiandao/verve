//! Borderless Material 3 Expressive table header and row renderer for active and closed
//! connections, with responsive hiding of secondary columns (`Process` / `Duration`) below 960px.

use std::collections::VecDeque;
use std::sync::Arc;

use gpui::{
    AnyElement, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, div, prelude::FluentBuilder, px,
};
use gpui_material::Text;
use gpui_material::theme::ColorRole;
use gpui_material_symbols::Symbol;
use verve_core::ClosedConnectionInfo;
use verve_core::kernel::ConnectionInfo;
use verve_ui_kit::{
    ThemeTokens, TonalPill, TonalPillTone, format_bytes_shared, format_elapsed_compact_shared,
    format_unix_time_hms_ms, write_throughput_bps,
};

use crate::bridge::{CommandDispatcher, UiStore};
use crate::shell::ShellHandle;
use crate::shell::nav::symbol_icon;

use super::super::{ActivityView, render_row_icon_button};
use super::detail_sheet::open_connection_detail_sheet;
use super::model::{
    ConnectionSortColumn, ConnectionsViewMode, SortDirection, connection_elapsed_secs,
    effective_host, format_matched_rule,
};
use super::quick_rule_sheet::open_quick_rule_sheet;

const CONNECTION_ROW_HEIGHT_PX: f32 = 48.0;

#[derive(Clone)]
pub(crate) enum ConnectionRowSource {
    Active {
        source: Arc<Vec<ConnectionInfo>>,
        now_unix_ms: u64,
    },
    Closed {
        source: Arc<VecDeque<ClosedConnectionInfo>>,
    },
}

impl ConnectionRowSource {
    fn get(&self, src_idx: usize) -> Option<(&ConnectionInfo, Option<u64>)> {
        match self {
            Self::Active { source, .. } => source.get(src_idx).map(|c| (c, None)),
            Self::Closed { source } => source
                .get(src_idx)
                .map(|entry| (&entry.info, Some(entry.closed_unix_ms))),
        }
    }

    fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }
}

fn render_sort_header_cell(
    id: &'static str,
    label: String,
    column: ConnectionSortColumn,
    active_col: ConnectionSortColumn,
    active_dir: SortDirection,
    tokens: &ThemeTokens,
    view: WeakEntity<ActivityView>,
) -> gpui::Stateful<gpui::Div> {
    let is_active = active_col == column;
    let chevron = if is_active {
        Some(match active_dir {
            SortDirection::Ascending => Symbol::KEYBOARD_ARROW_UP,
            SortDirection::Descending => Symbol::KEYBOARD_ARROW_DOWN,
        })
    } else {
        None
    };

    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .cursor_pointer()
        .text_color(if is_active {
            tokens.primary
        } else {
            tokens.on_surface_variant
        })
        .on_click(move |_, _, cx| {
            let _ = view.update(cx, |this, cx| {
                this.toggle_connection_sort(column, cx);
            });
        })
        .child(
            Text::label_medium(label)
                .emphasized(is_active)
                .color(if is_active {
                    ColorRole::Primary
                } else {
                    ColorRole::OnSurfaceVariant
                }),
        )
        .when_some(chevron, |el, sym| el.child(symbol_icon(sym).size(px(15.0))))
}

pub(crate) fn render_table_header(
    view_mode: ConnectionsViewMode,
    active_col: ConnectionSortColumn,
    active_dir: SortDirection,
    show_secondary_cols: bool,
    tokens: &ThemeTokens,
    view: WeakEntity<ActivityView>,
) -> AnyElement {
    let rate_or_closed_label = match view_mode {
        ConnectionsViewMode::Active => rust_i18n::t!("activity.connections.col_rate").into_owned(),
        ConnectionsViewMode::Closed => {
            rust_i18n::t!("activity.connections.detail_closed_at").into_owned()
        }
    };

    div()
        .w_full()
        .h(px(42.0))
        .px(px(20.0))
        .bg(tokens.surface_container)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(
            render_sort_header_cell(
                "activity-sort-host",
                rust_i18n::t!("activity.connections.col_host").into_owned(),
                ConnectionSortColumn::Host,
                active_col,
                active_dir,
                tokens,
                view.clone(),
            )
            .flex_1()
            .min_w(px(132.0)),
        )
        .child(
            div().w(px(104.0)).flex_none().child(
                Text::label_medium(rust_i18n::t!("activity.connections.col_chain").into_owned())
                    .color(ColorRole::OnSurfaceVariant),
            ),
        )
        .child(
            div().w(px(112.0)).flex_none().child(
                Text::label_medium(rust_i18n::t!("activity.connections.col_rule").into_owned())
                    .color(ColorRole::OnSurfaceVariant),
            ),
        )
        .when(show_secondary_cols, |row| {
            row.child(
                div().w(px(88.0)).flex_none().child(
                    Text::label_medium(
                        rust_i18n::t!("activity.connections.col_process").into_owned(),
                    )
                    .color(ColorRole::OnSurfaceVariant),
                ),
            )
        })
        .child(
            render_sort_header_cell(
                "activity-sort-rate",
                rate_or_closed_label,
                ConnectionSortColumn::Rate,
                active_col,
                active_dir,
                tokens,
                view.clone(),
            )
            .w(px(120.0))
            .flex_none(),
        )
        .child(
            render_sort_header_cell(
                "activity-sort-total",
                rust_i18n::t!("activity.connections.col_total").into_owned(),
                ConnectionSortColumn::Total,
                active_col,
                active_dir,
                tokens,
                view.clone(),
            )
            .w(px(80.0))
            .flex_none(),
        )
        .when(show_secondary_cols, |row| {
            row.child(
                render_sort_header_cell(
                    "activity-sort-duration",
                    rust_i18n::t!("activity.connections.col_duration").into_owned(),
                    ConnectionSortColumn::Duration,
                    active_col,
                    active_dir,
                    tokens,
                    view,
                )
                .w(px(60.0))
                .flex_none(),
            )
        })
        .child(
            div().w(px(64.0)).flex_none().flex().justify_end().child(
                Text::label_medium(rust_i18n::t!("activity.connections.col_actions").into_owned())
                    .color(ColorRole::OnSurfaceVariant),
            ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_connection_row(
    ix: usize,
    src_idx: usize,
    source: &ConnectionRowSource,
    show_secondary_cols: bool,
    tokens: &ThemeTokens,
    mono_font: &SharedString,
    store: &Entity<UiStore>,
    commands: &CommandDispatcher,
    shell: &ShellHandle,
    quick_rule_tooltip: &SharedString,
    close_tooltip: &SharedString,
) -> AnyElement {
    let Some((conn, closed_unix_ms)) = source.get(src_idx) else {
        return div().into_any_element();
    };
    let is_active = source.is_active();
    let host_label: SharedString = match effective_host(conn) {
        "--" => SharedString::new_static("--"),
        host => SharedString::from(host.to_owned()),
    };
    let is_udp = conn.network.eq_ignore_ascii_case("udp");
    let proto_label: SharedString = if is_udp {
        SharedString::new_static("UDP")
    } else if conn.network.eq_ignore_ascii_case("tcp") {
        SharedString::new_static("TCP")
    } else {
        SharedString::from(conn.network.to_ascii_uppercase())
    };
    let chain_label: SharedString = match conn.chains.as_slice() {
        [] => SharedString::new_static("--"),
        [only] => SharedString::from(only.clone()),
        many => SharedString::from(many.join(" → ")),
    };
    let rule_label: SharedString =
        if conn.rule.trim().is_empty() && conn.rule_payload.trim().is_empty() {
            SharedString::new_static("--")
        } else {
            SharedString::from(format_matched_rule(conn))
        };
    let process_label: Option<SharedString> = show_secondary_cols.then(|| {
        if conn.process.trim().is_empty() {
            SharedString::new_static("--")
        } else {
            SharedString::from(conn.process.clone())
        }
    });
    let rate_or_closed_label: SharedString = match source {
        ConnectionRowSource::Active { .. } => {
            if conn.download_bps == 0 && conn.upload_bps == 0 {
                SharedString::new_static("↓0 B/s / ↑0 B/s")
            } else {
                let mut out = String::with_capacity(28);
                out.push('↓');
                write_throughput_bps(&mut out, conn.download_bps);
                out.push_str(" / ↑");
                write_throughput_bps(&mut out, conn.upload_bps);
                SharedString::from(out)
            }
        }
        ConnectionRowSource::Closed { .. } => {
            SharedString::from(format_unix_time_hms_ms(closed_unix_ms.unwrap_or(0) as i64))
        }
    };
    let total_label = format_bytes_shared(conn.download_bytes.saturating_add(conn.upload_bytes));
    let duration_label: Option<SharedString> = show_secondary_cols.then(|| {
        let duration_secs = match source {
            ConnectionRowSource::Active { now_unix_ms, .. } => {
                connection_elapsed_secs(conn, *now_unix_ms)
            }
            ConnectionRowSource::Closed { .. } => {
                if conn.start_unix_ms == 0 {
                    0
                } else {
                    closed_unix_ms
                        .unwrap_or(0)
                        .saturating_sub(conn.start_unix_ms)
                        / 1_000
                }
            }
        };
        format_elapsed_compact_shared(duration_secs)
    });

    let detail_source = source.clone();
    let detail_store = store.clone();
    let detail_commands = commands.clone();
    let detail_shell = shell.clone();

    let rclick_source = source.clone();
    let rclick_store = store.clone();
    let rclick_commands = commands.clone();
    let rclick_shell = shell.clone();

    let qr_source = source.clone();
    let qr_store = store.clone();
    let qr_commands = commands.clone();
    let qr_shell = shell.clone();
    let qr_id = if is_active {
        format!("activity-conn-quick-rule-{ix}")
    } else {
        format!("activity-closed-conn-quick-rule-{ix}")
    };
    let qr_tip_id = format!("{qr_id}-tip");
    let quick_rule_btn = render_row_icon_button(
        qr_id,
        qr_tip_id,
        quick_rule_tooltip.clone(),
        Symbol::ADD_CIRCLE,
        false,
        move |window, cx| {
            if let Some((conn, _)) = qr_source.get(src_idx) {
                let _ = open_quick_rule_sheet(
                    conn.clone(),
                    qr_store.clone(),
                    qr_commands.clone(),
                    qr_shell.clone(),
                    window,
                    cx,
                );
            }
        },
    );

    let close_btn = is_active.then(|| {
        let close_source = source.clone();
        let close_commands = commands.clone();
        render_row_icon_button(
            format!("activity-conn-close-{ix}"),
            format!("activity-conn-close-{ix}-tip"),
            close_tooltip.clone(),
            Symbol::CLOSE,
            true,
            move |_, _| {
                if let Some((conn, _)) = close_source.get(src_idx) {
                    close_commands.close_connection(Some(conn.id.clone()));
                }
            },
        )
    });

    let hover_bg = tokens.surface_container;
    let row_id = if is_active {
        ("activity-conn-row", ix)
    } else {
        ("activity-closed-conn-row", ix)
    };
    let actions_id = if is_active {
        ("activity-conn-actions", ix)
    } else {
        ("activity-closed-conn-actions", ix)
    };

    div()
        .w_full()
        .h(px(CONNECTION_ROW_HEIGHT_PX))
        .px(px(8.0))
        .py(px(2.0))
        .child(
            div()
                .id(row_id)
                .size_full()
                .px(px(12.0))
                .rounded(px(14.0))
                .hover(move |style| style.bg(hover_bg))
                .cursor_pointer()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .on_click(move |_, window, cx| {
                    if let Some((conn, closed_ms)) = detail_source.get(src_idx) {
                        let _ = open_connection_detail_sheet(
                            conn.clone(),
                            closed_ms,
                            detail_store.clone(),
                            detail_commands.clone(),
                            detail_shell.clone(),
                            window,
                            cx,
                        );
                    }
                })
                .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                    cx.stop_propagation();
                    if let Some((conn, _)) = rclick_source.get(src_idx) {
                        let _ = open_quick_rule_sheet(
                            conn.clone(),
                            rclick_store.clone(),
                            rclick_commands.clone(),
                            rclick_shell.clone(),
                            window,
                            cx,
                        );
                    }
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(132.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(TonalPill::new(proto_label).tone(if is_udp {
                            TonalPillTone::Secondary
                        } else {
                            TonalPillTone::Primary
                        }))
                        .child(
                            div().flex_1().min_w_0().child(
                                Text::body_small(host_label)
                                    .emphasized(true)
                                    .font_family(mono_font.clone())
                                    .truncate_to_container()
                                    .color_override(tokens.on_surface),
                            ),
                        ),
                )
                .child(
                    div().w(px(104.0)).flex_none().child(
                        Text::body_small(chain_label)
                            .emphasized(true)
                            .truncate_to_container()
                            .color_override(tokens.on_surface),
                    ),
                )
                .child(
                    div().w(px(112.0)).flex_none().child(
                        Text::body_small(rule_label)
                            .truncate_to_container()
                            .color_override(tokens.on_surface_variant),
                    ),
                )
                .when_some(process_label, |row, label| {
                    row.child(
                        div().w(px(88.0)).flex_none().child(
                            Text::body_small(label)
                                .truncate_to_container()
                                .color_override(tokens.on_surface_variant),
                        ),
                    )
                })
                .child(
                    div().w(px(120.0)).flex_none().child(
                        Text::body_small(rate_or_closed_label)
                            .emphasized(is_active)
                            .font_family(mono_font.clone())
                            .truncate_to_container()
                            .color_override(if is_active {
                                tokens.on_surface
                            } else {
                                tokens.on_surface_variant
                            }),
                    ),
                )
                .child(
                    div().w(px(80.0)).flex_none().child(
                        Text::body_small(total_label)
                            .font_family(mono_font.clone())
                            .truncate_to_container()
                            .color_override(tokens.on_surface_variant),
                    ),
                )
                .when_some(duration_label, |row, label| {
                    row.child(
                        div().w(px(60.0)).flex_none().child(
                            Text::body_small(label)
                                .font_family(mono_font.clone())
                                .truncate_to_container()
                                .color_override(tokens.on_surface_variant),
                        ),
                    )
                })
                .child(
                    div()
                        .id(actions_id)
                        .w(px(64.0))
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap(px(2.0))
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(quick_rule_btn)
                        .when_some(close_btn, |el, btn| el.child(btn)),
                ),
        )
        .into_any_element()
}
