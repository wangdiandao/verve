//! Scoped right-hand side sheet for inspecting a sanitized [`DiagnosticPreview`]
//! prior to exporting a `.zip` diagnostic bundle.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, ClipboardItem, Context, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_material::theme::ColorRole;
use gpui_material::{
    Button, ControlSize, Scrollbar, SelectableText, SelectableTextGroup, SemanticTone, Text,
};
use gpui_material_symbols::Symbol;
use verve_core::{ConnectionQualityCheckId, ConnectionQualitySeverity, DiagnosticPreview};
use verve_ui_kit::{
    EditorialHeader, EmptyCanvas, ModeButtonGroup, ModeOption, MorphLoader, SegmentedGroup,
    SegmentedRow, SheetBody, SheetFooter, ThemeTokens, TonalPill, TonalPillTone, mono_font_family,
    theme_tokens,
};

use super::tonal_banner;
use crate::bridge::CommandDispatcher;
use crate::shell::nav::symbol_icon;

fn takeover_row(
    label: String,
    requested: bool,
    observed: bool,
    verifying: bool,
    running: bool,
) -> SegmentedRow {
    let target = if requested {
        rust_i18n::t!("settings.maintenance.diagnostics.requested_on")
    } else {
        rust_i18n::t!("settings.maintenance.diagnostics.requested_off")
    };
    let (actual, tone) = if verifying {
        (
            rust_i18n::t!("settings.maintenance.diagnostics.verifying"),
            TonalPillTone::Info,
        )
    } else {
        let status = if observed {
            rust_i18n::t!("settings.maintenance.diagnostics.observed_on")
        } else {
            rust_i18n::t!("settings.maintenance.diagnostics.observed_off")
        };
        let tone = if requested != observed || (observed && !running) {
            TonalPillTone::Warning
        } else if observed {
            TonalPillTone::Success
        } else {
            TonalPillTone::Neutral
        };
        (status, tone)
    };
    SegmentedRow::new()
        .padding_x(px(14.))
        .padding_y(px(12.))
        .child(
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(Text::title_small(label))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(TonalPill::new(target.into_owned()))
                        .child(TonalPill::new(actual.into_owned()).tone(tone)),
                ),
        )
}

fn takeover_section(preview: &DiagnosticPreview) -> impl IntoElement {
    let state = &preview.takeover;
    let mut header = div()
        .w_full()
        .flex()
        .flex_wrap()
        .gap(px(8.))
        .items_center()
        .child(
            EditorialHeader::new(
                rust_i18n::t!("settings.maintenance.diagnostics.takeover").into_owned(),
            )
            .section(),
        );
    if !state.kernel_running {
        header = header.child(
            TonalPill::new(rust_i18n::t!("settings.maintenance.diagnostics.stopped").into_owned())
                .tone(TonalPillTone::Warning),
        );
    }
    if let Some(version) = state.service_version.as_deref() {
        header = header.child(TonalPill::new(
            rust_i18n::t!(
                "settings.maintenance.diagnostics.service",
                version = version
            )
            .into_owned(),
        ));
    }
    let mut group = SegmentedGroup::new()
        .row(takeover_row(
            rust_i18n::t!("tray.system_proxy").into_owned(),
            state.proxy_requested,
            state.proxy_observed,
            false,
            state.kernel_running,
        ))
        .row(takeover_row(
            rust_i18n::t!("tray.tun_mode").into_owned(),
            state.tun_requested,
            state.tun_observed,
            state.tun_verifying,
            state.kernel_running,
        ));
    if let Some(fault) = &state.fault {
        group = group.row(
            SegmentedRow::new()
                .padding_x(px(14.))
                .padding_y(px(12.))
                .child(
                    Text::body_medium(crate::i18n::localize_runtime_fault(fault))
                        .color(ColorRole::Error),
                ),
        );
    }
    div()
        .id("diagnostics-takeover")
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(header)
        .child(group)
}

/// Active section displayed inside [`DiagnosticPreviewSheet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiagnosticSection {
    /// Sanitized system summary, network interfaces, and `system-info.json`.
    #[default]
    Summary,
    /// Redacted `settings.toml`.
    Settings,
    /// Redacted `local.toml`.
    Local,
    /// Redacted compiled `runtime/active.yaml`.
    ActiveYaml,
    /// Redacted recent logs tail.
    RecentLogs,
}

impl DiagnosticSection {
    /// Stable string identifier for segmented controls.
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::Settings => "settings",
            Self::Local => "local",
            Self::ActiveYaml => "active_yaml",
            Self::RecentLogs => "recent_logs",
        }
    }

    /// Parses a [`DiagnosticSection`] from its stable string identifier.
    pub fn from_id_str(id: &str) -> Self {
        match id {
            "settings" => Self::Settings,
            "local" => Self::Local,
            "active_yaml" => Self::ActiveYaml,
            "recent_logs" => Self::RecentLogs,
            _ => Self::Summary,
        }
    }
}

/// Scoped `640px` right-hand side sheet inspecting sanitized diagnostics before export.
pub struct DiagnosticPreviewSheet {
    commands: CommandDispatcher,
    preview: Option<DiagnosticPreview>,
    loading: bool,
    exporting: bool,
    error_message: Option<String>,
    active_section: DiagnosticSection,
    selection_group: SelectableTextGroup,
    scroll: ScrollHandle,
}

impl DiagnosticPreviewSheet {
    /// Creates a new [`DiagnosticPreviewSheet`] and immediately fetches a sanitized preview.
    pub fn new(commands: CommandDispatcher, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let selection_group = SelectableTextGroup::new("diagnostics-preview", cx);
        let mut sheet = Self {
            commands,
            preview: None,
            loading: false,
            exporting: false,
            error_message: None,
            active_section: DiagnosticSection::Summary,
            selection_group,
            scroll: ScrollHandle::new(),
        };
        sheet.reload_preview(window, cx);
        sheet
    }

    /// Returns the loaded [`DiagnosticPreview`], if available.
    #[must_use]
    pub fn preview(&self) -> Option<&DiagnosticPreview> {
        self.preview.as_ref()
    }

    /// Returns `true` while the sanitized preview is being constructed.
    #[must_use]
    pub const fn is_loading(&self) -> bool {
        self.loading
    }

    /// Returns the most recent preview load error, if any.
    #[must_use]
    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    /// Returns the currently selected [`DiagnosticSection`].
    #[must_use]
    pub const fn active_section(&self) -> DiagnosticSection {
        self.active_section
    }

    /// Switches the active preview section.
    pub fn set_section(&mut self, section: DiagnosticSection, cx: &mut Context<Self>) {
        if self.active_section != section {
            self.active_section = section;
            cx.notify();
        }
    }

    /// Rebuilds the sanitized diagnostic preview asynchronously.
    pub fn reload_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.error_message = None;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.build_diagnostic_preview().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.loading = false;
                        match res {
                            Ok(preview) => {
                                this.preview = Some(preview);
                                this.error_message = None;
                            }
                            Err(err) => {
                                this.error_message = Some(crate::i18n::localize_core_error(&err));
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    /// Exports the sanitized `.zip` diagnostic bundle to the managed app data directory.
    pub fn export_bundle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.exporting {
            return;
        }
        self.exporting = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = async {
                    let dirs = commands.request_get_app_directories().await?;
                    let ts = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    let dest = dirs.data_dir.join(format!("verve-diagnostics-{ts}.zip"));
                    commands.export_diagnostic_bundle(dest.clone()).await?;
                    Ok::<PathBuf, verve_core::CoreError>(dest)
                }
                .await;

                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.exporting = false;
                        cx.notify();
                    });
                    match res {
                        Ok(dest) => {
                            let path_display = dest.display().to_string();
                            commands.notify_info(
                                rust_i18n::t!(
                                    "settings.maintenance.diagnostics.export_success_toast",
                                    path = path_display.as_str()
                                )
                                .into_owned(),
                            );
                        }
                        Err(err) => commands.notify_core_error(&err),
                    }
                });
            })
            .detach();
    }

    fn current_section_text(&self) -> Option<String> {
        let preview = self.preview.as_ref()?;
        Some(match self.active_section {
            DiagnosticSection::Summary => {
                format!("{}\n\n{}", preview.summary_text, preview.system_info_json)
            }
            DiagnosticSection::Settings => preview.redacted_settings_toml.clone(),
            DiagnosticSection::Local => preview.redacted_local_toml.clone(),
            DiagnosticSection::ActiveYaml => preview.redacted_active_yaml.clone(),
            DiagnosticSection::RecentLogs => preview.recent_logs_tail.clone(),
        })
    }

    fn render_code_block(
        id: &'static str,
        content: &str,
        empty_label: String,
        mono_font: &SharedString,
        tokens: &ThemeTokens,
        group: SelectableTextGroup,
        document_order: u64,
    ) -> AnyElement {
        if content.trim().is_empty() {
            return EmptyCanvas::new(empty_label)
                .icon(symbol_icon(Symbol::DESCRIPTION).size(px(28.0)))
                .into_any_element();
        }

        div()
            .w_full()
            .p(px(16.0))
            .rounded(px(20.0))
            .bg(tokens.surface_container_lowest)
            .font_family(mono_font.clone())
            .child(
                SelectableText::body_small(id, content.to_owned())
                    .color(ColorRole::OnSurface)
                    .group(&group)
                    .document_order(document_order),
            )
            .into_any_element()
    }
}

impl Render for DiagnosticPreviewSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let mono_font = mono_font_family(cx);

        let sec_view = cx.weak_entity();
        let section_switcher = ModeButtonGroup::new(
            "diagnostics-preview-sections",
            rust_i18n::t!("settings.maintenance.diagnostics.preview_title").into_owned(),
            [
                ModeOption::new(
                    "summary",
                    rust_i18n::t!("settings.maintenance.diagnostics.tab_summary").into_owned(),
                ),
                ModeOption::new(
                    "settings",
                    rust_i18n::t!("settings.maintenance.diagnostics.tab_settings").into_owned(),
                ),
                ModeOption::new(
                    "local",
                    rust_i18n::t!("settings.maintenance.diagnostics.tab_local").into_owned(),
                ),
                ModeOption::new(
                    "active_yaml",
                    rust_i18n::t!("settings.maintenance.diagnostics.tab_active_yaml").into_owned(),
                ),
                ModeOption::new(
                    "recent_logs",
                    rust_i18n::t!("settings.maintenance.diagnostics.tab_logs").into_owned(),
                ),
            ],
        )
        .size(ControlSize::Small)
        .selected(self.active_section.id_str())
        .on_change(move |selected, _, cx| {
            let next = DiagnosticSection::from_id_str(selected.as_ref());
            let _ = sec_view.update(cx, |this, cx| {
                this.set_section(next, cx);
            });
        });

        let body: AnyElement = if self.loading && self.preview.is_none() {
            div()
                .flex_1()
                .py(px(48.0))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(14.0))
                .child(
                    MorphLoader::new(
                        "diagnostics-preview-center-loader",
                        rust_i18n::t!("settings.maintenance.diagnostics.loading").into_owned(),
                    )
                    .size(px(48.0))
                    .contained(true),
                )
                .child(
                    Text::body_medium(
                        rust_i18n::t!("settings.maintenance.diagnostics.loading").into_owned(),
                    )
                    .color(ColorRole::OnSurfaceVariant),
                )
                .into_any_element()
        } else if let Some(err) = self.error_message.as_ref() {
            tonal_banner(
                "diagnostics-preview-error",
                err.clone(),
                SemanticTone::Danger,
            )
            .icon(symbol_icon(Symbol::ERROR))
            .into_any_element()
        } else if let Some(preview) = self.preview.as_ref() {
            match self.active_section {
                DiagnosticSection::Summary => {
                    let optimal_count = preview
                        .connection_quality_checks
                        .iter()
                        .filter(|check| check.severity == ConnectionQualitySeverity::Ok)
                        .count();
                    let quality_group = SegmentedGroup::new().rows(
                        preview.connection_quality_checks.iter().map(|check| {
                            let (title, hint) = match check.id {
                                ConnectionQualityCheckId::DualTakeover => (
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.quality_checks.dual_takeover.title"
                                    )
                                    .into_owned(),
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.quality_checks.dual_takeover.hint"
                                    )
                                    .into_owned(),
                                ),
                                ConnectionQualityCheckId::TunStackOrStrictRoute => (
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.quality_checks.tun_stack_or_strict_route.title"
                                    )
                                    .into_owned(),
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.quality_checks.tun_stack_or_strict_route.hint"
                                    )
                                    .into_owned(),
                                ),
                                ConnectionQualityCheckId::AutoCloseDisabled => (
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.quality_checks.auto_close_disabled.title"
                                    )
                                    .into_owned(),
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.quality_checks.auto_close_disabled.hint"
                                    )
                                    .into_owned(),
                                ),
                                ConnectionQualityCheckId::TcpConcurrentDisabled => (
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.quality_checks.tcp_concurrent_disabled.title"
                                    )
                                    .into_owned(),
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.quality_checks.tcp_concurrent_disabled.hint"
                                    )
                                    .into_owned(),
                                ),
                                ConnectionQualityCheckId::DnsHeavyFallback => (
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.quality_checks.dns_heavy_fallback.title"
                                    )
                                    .into_owned(),
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.quality_checks.dns_heavy_fallback.hint"
                                    )
                                    .into_owned(),
                                ),
                            };
                            let (status_label, status_tone) = match check.severity {
                                ConnectionQualitySeverity::Ok => (
                                    rust_i18n::t!("settings.maintenance.diagnostics.quality_ok")
                                        .into_owned(),
                                    TonalPillTone::Success,
                                ),
                                ConnectionQualitySeverity::Warning => (
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.quality_warning"
                                    )
                                    .into_owned(),
                                    TonalPillTone::Warning,
                                ),
                            };
                            let mut row_content = div()
                                .id(SharedString::from(format!(
                                    "diagnostics-quality-check-{}",
                                    check.id.as_str()
                                )))
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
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
                                                .flex_wrap()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(
                                                    Text::body_medium(title)
                                                        .emphasized(true)
                                                        .color(ColorRole::OnSurface),
                                                )
                                                .child(
                                                    TonalPill::new(status_label)
                                                        .tone(status_tone)
                                                        .leading_dot(true),
                                                ),
                                        )
                                        .child(
                                            div().font_family(mono_font.clone()).child(
                                                Text::body_small(check.detail.clone())
                                                    .color(ColorRole::OnSurfaceVariant),
                                            ),
                                        ),
                                );
                            if check.severity == ConnectionQualitySeverity::Warning {
                                row_content = row_content.child(
                                    Text::body_small(hint).color(ColorRole::OnSurfaceVariant),
                                );
                            }
                            SegmentedRow::new().padding_y(px(12.0)).child(row_content)
                        }),
                    );

                    let quality_section = div()
                        .id("diagnostics-quality-check-section")
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div().px(px(4.0)).child(
                                EditorialHeader::new(
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.quality_title",
                                        optimal = optimal_count,
                                        total = preview.connection_quality_checks.len()
                                    )
                                    .into_owned(),
                                )
                                .section(),
                            ),
                        )
                        .child(quality_group);

                    let iface_group = if preview.network_interfaces.is_empty() {
                        SegmentedGroup::new().row(
                            SegmentedRow::new()
                                .child(Text::body_medium("--").color(ColorRole::OnSurfaceVariant)),
                        )
                    } else {
                        SegmentedGroup::new().rows(preview.network_interfaces.iter().map(|iface| {
                            let addrs = iface
                                .ipv4_addrs
                                .iter()
                                .chain(iface.ipv6_addrs.iter())
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(", ");
                            let addr_label = if addrs.is_empty() {
                                "--".to_owned()
                            } else {
                                addrs
                            };
                            let status = if iface.is_up {
                                rust_i18n::t!("settings.maintenance.diagnostics.iface_up")
                                    .into_owned()
                            } else {
                                rust_i18n::t!("settings.maintenance.diagnostics.iface_down")
                                    .into_owned()
                            };
                            let status_tone = if iface.is_up {
                                TonalPillTone::Success
                            } else {
                                TonalPillTone::Neutral
                            };
                            let (kind_tag, kind_tone) = if iface.is_tun_like {
                                ("TUN".to_owned(), TonalPillTone::Primary)
                            } else if iface.is_loopback {
                                (
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.iface_loopback"
                                    )
                                    .into_owned(),
                                    TonalPillTone::Neutral,
                                )
                            } else {
                                (
                                    rust_i18n::t!("settings.maintenance.diagnostics.iface_nic")
                                        .into_owned(),
                                    TonalPillTone::Secondary,
                                )
                            };
                            let title = if iface.description.trim().is_empty() {
                                iface.name.clone()
                            } else {
                                format!("{} — {}", iface.name, iface.description)
                            };

                            SegmentedRow::new().padding_y(px(12.0)).child(
                                div()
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
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                Text::body_medium(title)
                                                    .emphasized(true)
                                                    .color(ColorRole::OnSurface),
                                            )
                                            .child(TonalPill::new(kind_tag).tone(kind_tone))
                                            .child(
                                                TonalPill::new(status)
                                                    .tone(status_tone)
                                                    .leading_dot(true),
                                            ),
                                    )
                                    .child(
                                        div().font_family(mono_font.clone()).child(
                                            Text::body_small(addr_label)
                                                .color(ColorRole::OnSurfaceVariant),
                                        ),
                                    ),
                            )
                        }))
                    };

                    let iface_section = div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div().px(px(4.0)).child(
                                EditorialHeader::new(
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.interfaces_title",
                                        count = preview.network_interfaces.len()
                                    )
                                    .into_owned(),
                                )
                                .section(),
                            ),
                        )
                        .child(iface_group);

                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(14.0))
                        .child(Self::render_code_block(
                            "diagnostics-preview-summary-text",
                            &preview.summary_text,
                            rust_i18n::t!("settings.maintenance.diagnostics.empty_section")
                                .into_owned(),
                            &mono_font,
                            &tokens,
                            self.selection_group.clone(),
                            0,
                        ))
                        .child(takeover_section(preview))
                        .child(quality_section)
                        .child(iface_section)
                        .child(Self::render_code_block(
                            "diagnostics-preview-system-info",
                            &preview.system_info_json,
                            rust_i18n::t!("settings.maintenance.diagnostics.empty_section")
                                .into_owned(),
                            &mono_font,
                            &tokens,
                            self.selection_group.clone(),
                            1,
                        ))
                        .into_any_element()
                }
                DiagnosticSection::Settings => Self::render_code_block(
                    "diagnostics-preview-settings-text",
                    &preview.redacted_settings_toml,
                    rust_i18n::t!("settings.maintenance.diagnostics.empty_section").into_owned(),
                    &mono_font,
                    &tokens,
                    self.selection_group.clone(),
                    0,
                ),
                DiagnosticSection::Local => Self::render_code_block(
                    "diagnostics-preview-local-text",
                    &preview.redacted_local_toml,
                    rust_i18n::t!("settings.maintenance.diagnostics.empty_section").into_owned(),
                    &mono_font,
                    &tokens,
                    self.selection_group.clone(),
                    0,
                ),
                DiagnosticSection::ActiveYaml => Self::render_code_block(
                    "diagnostics-preview-active-yaml-text",
                    &preview.redacted_active_yaml,
                    rust_i18n::t!("settings.maintenance.diagnostics.empty_section").into_owned(),
                    &mono_font,
                    &tokens,
                    self.selection_group.clone(),
                    0,
                ),
                DiagnosticSection::RecentLogs => Self::render_code_block(
                    "diagnostics-preview-recent-logs-text",
                    &preview.recent_logs_tail,
                    rust_i18n::t!("settings.maintenance.diagnostics.empty_section").into_owned(),
                    &mono_font,
                    &tokens,
                    self.selection_group.clone(),
                    0,
                ),
            }
        } else {
            EmptyCanvas::new(
                rust_i18n::t!("settings.maintenance.diagnostics.empty_section").into_owned(),
            )
            .icon(symbol_icon(Symbol::DESCRIPTION).size(px(28.0)))
            .into_any_element()
        };

        let copy_text = self.current_section_text();
        let copy_cmd = self.commands.clone();
        let copy_btn = Button::tonal(
            "diagnostics-preview-copy",
            rust_i18n::t!("common.copy").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::CONTENT_COPY))
        .disabled(copy_text.is_none())
        .on_activate(move |_, cx| {
            if let Some(text) = copy_text.as_ref() {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                copy_cmd.notify_info(
                    rust_i18n::t!("settings.maintenance.diagnostics.copied_toast").into_owned(),
                );
            }
        });

        let refresh_view = cx.weak_entity();
        let refresh_busy = self.loading;
        let refresh_btn = Button::tonal(
            "diagnostics-preview-refresh",
            rust_i18n::t!("common.refresh").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::REFRESH))
        .loading(refresh_busy)
        .on_activate(move |window, cx| {
            let _ = refresh_view.update(cx, |this, cx| {
                this.reload_preview(window, cx);
            });
        });

        let export_view = cx.weak_entity();
        let export_busy = self.exporting;
        let export_btn = Button::filled(
            "diagnostics-preview-export",
            rust_i18n::t!("settings.maintenance.diagnostics.export_btn").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::DOWNLOAD))
        .loading(export_busy)
        .on_activate(move |window, cx| {
            let _ = export_view.update(cx, |this, cx| {
                this.export_bundle(window, cx);
            });
        });

        div()
            .id("diagnostics-preview-sheet")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(div().flex_none().w_full().child(section_switcher))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("diagnostics-preview-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(SheetBody::new().child(body)),
                    )
                    .child(Scrollbar::vertical(
                        "diagnostics-preview-scrollbar",
                        &self.scroll,
                    )),
            )
            .child(
                SheetFooter::new()
                    .child(refresh_btn)
                    .child(copy_btn)
                    .child(export_btn),
            )
    }
}
