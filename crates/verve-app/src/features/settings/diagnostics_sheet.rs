//! Scoped right-hand side sheet for inspecting a sanitized [`DiagnosticPreview`]
//! prior to exporting a `.zip` diagnostic bundle.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, ClipboardItem, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_material::{
    Banner, Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ButtonVariant, Divider,
    SemanticTone,
};
use gpui_material_symbols::Symbol;
use verve_core::DiagnosticPreview;
use verve_ui_kit::{EmptyState, ThemeTokens, theme_tokens};

use crate::bridge::CommandDispatcher;
use crate::features::activity::mono_font_family;
use crate::shell::nav::symbol_icon;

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
    scroll: ScrollHandle,
}

impl DiagnosticPreviewSheet {
    /// Creates a new [`DiagnosticPreviewSheet`] and immediately fetches a sanitized preview.
    pub fn new(commands: CommandDispatcher, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut sheet = Self {
            commands,
            preview: None,
            loading: false,
            exporting: false,
            error_message: None,
            active_section: DiagnosticSection::Summary,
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
                                this.error_message = Some(err.to_string());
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
                        Err(err) => commands.notify_error(err.to_string()),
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
        content: &str,
        empty_label: String,
        mono_font: &SharedString,
        tokens: &ThemeTokens,
    ) -> AnyElement {
        if content.trim().is_empty() {
            return div()
                .p(px(16.0))
                .rounded(px(12.0))
                .bg(tokens.surface_container_low)
                .border_1()
                .border_color(tokens.outline_variant)
                .child(EmptyState::new(empty_label, ""))
                .into_any_element();
        }

        div()
            .w_full()
            .p(px(12.0))
            .rounded(px(12.0))
            .bg(tokens.surface_container_low)
            .border_1()
            .border_color(tokens.outline_variant)
            .font_family(mono_font.clone())
            .text_xs()
            .text_color(tokens.on_surface)
            .child(content.to_owned())
            .into_any_element()
    }
}

impl Render for DiagnosticPreviewSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let mono_font = mono_font_family(cx);

        let sec_view = cx.weak_entity();
        let section_switcher = ButtonGroup::connected(
            "diagnostics-preview-sections",
            rust_i18n::t!("settings.maintenance.diagnostics.preview_title").into_owned(),
            [
                ButtonGroupItem::new(
                    "summary",
                    rust_i18n::t!("settings.maintenance.diagnostics.tab_summary").into_owned(),
                ),
                ButtonGroupItem::new(
                    "settings",
                    rust_i18n::t!("settings.maintenance.diagnostics.tab_settings").into_owned(),
                ),
                ButtonGroupItem::new(
                    "local",
                    rust_i18n::t!("settings.maintenance.diagnostics.tab_local").into_owned(),
                ),
                ButtonGroupItem::new(
                    "active_yaml",
                    rust_i18n::t!("settings.maintenance.diagnostics.tab_active_yaml").into_owned(),
                ),
                ButtonGroupItem::new(
                    "recent_logs",
                    rust_i18n::t!("settings.maintenance.diagnostics.tab_logs").into_owned(),
                ),
            ],
        )
        .selection(
            ButtonGroupSelection::SingleRequired,
            [self.active_section.id_str().into()],
        )
        .on_change(move |selected, _, cx| {
            if let Some(first) = selected.first() {
                let next = DiagnosticSection::from_id_str(first.as_ref());
                let _ = sec_view.update(cx, |this, cx| {
                    this.set_section(next, cx);
                });
            }
        });

        let body: AnyElement = if self.loading && self.preview.is_none() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(tokens.on_surface_variant)
                .child(rust_i18n::t!("settings.maintenance.diagnostics.loading").into_owned())
                .into_any_element()
        } else if let Some(err) = self.error_message.as_ref() {
            Banner::new("diagnostics-preview-error", err.clone())
                .tone(SemanticTone::Danger)
                .icon(symbol_icon(Symbol::ERROR))
                .into_any_element()
        } else if let Some(preview) = self.preview.as_ref() {
            match self.active_section {
                DiagnosticSection::Summary => {
                    let mut iface_list = div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .p(px(12.0))
                        .rounded(px(12.0))
                        .bg(tokens.surface_container_low)
                        .border_1()
                        .border_color(tokens.outline_variant)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(tokens.primary)
                                .child(
                                    rust_i18n::t!(
                                        "settings.maintenance.diagnostics.interfaces_title",
                                        count = preview.network_interfaces.len()
                                    )
                                    .into_owned(),
                                ),
                        );

                    if preview.network_interfaces.is_empty() {
                        iface_list = iface_list.child(
                            div()
                                .text_xs()
                                .text_color(tokens.on_surface_variant)
                                .child("--"),
                        );
                    } else {
                        for iface in &preview.network_interfaces {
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
                            let status = if iface.is_up { "UP" } else { "DOWN" };
                            let kind_tag = if iface.is_tun_like {
                                "TUN"
                            } else if iface.is_loopback {
                                "Loopback"
                            } else {
                                "NIC"
                            };
                            let label = if iface.description.trim().is_empty() {
                                format!("{} [{kind_tag} · {status}]", iface.name)
                            } else {
                                format!(
                                    "{} — {} [{kind_tag} · {status}]",
                                    iface.name, iface.description
                                )
                            };
                            iface_list = iface_list.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .py(px(4.0))
                                    .border_t_1()
                                    .border_color(tokens.outline_variant)
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(tokens.on_surface)
                                            .child(label),
                                    )
                                    .child(
                                        div()
                                            .font_family(mono_font.clone())
                                            .text_xs()
                                            .text_color(tokens.on_surface_variant)
                                            .child(addr_label),
                                    ),
                            );
                        }
                    }

                    div()
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .child(Self::render_code_block(
                            &preview.summary_text,
                            rust_i18n::t!("settings.maintenance.diagnostics.empty_section")
                                .into_owned(),
                            &mono_font,
                            &tokens,
                        ))
                        .child(iface_list)
                        .child(Self::render_code_block(
                            &preview.system_info_json,
                            rust_i18n::t!("settings.maintenance.diagnostics.empty_section")
                                .into_owned(),
                            &mono_font,
                            &tokens,
                        ))
                        .into_any_element()
                }
                DiagnosticSection::Settings => Self::render_code_block(
                    &preview.redacted_settings_toml,
                    rust_i18n::t!("settings.maintenance.diagnostics.empty_section").into_owned(),
                    &mono_font,
                    &tokens,
                ),
                DiagnosticSection::Local => Self::render_code_block(
                    &preview.redacted_local_toml,
                    rust_i18n::t!("settings.maintenance.diagnostics.empty_section").into_owned(),
                    &mono_font,
                    &tokens,
                ),
                DiagnosticSection::ActiveYaml => Self::render_code_block(
                    &preview.redacted_active_yaml,
                    rust_i18n::t!("settings.maintenance.diagnostics.empty_section").into_owned(),
                    &mono_font,
                    &tokens,
                ),
                DiagnosticSection::RecentLogs => Self::render_code_block(
                    &preview.recent_logs_tail,
                    rust_i18n::t!("settings.maintenance.diagnostics.empty_section").into_owned(),
                    &mono_font,
                    &tokens,
                ),
            }
        } else {
            EmptyState::new(
                rust_i18n::t!("settings.maintenance.diagnostics.empty_section").into_owned(),
                "",
            )
            .into_any_element()
        };

        let copy_text = self.current_section_text();
        let copy_cmd = self.commands.clone();
        let copy_btn = Button::new(
            "diagnostics-preview-copy",
            rust_i18n::t!("common.copy").into_owned(),
        )
        .variant(ButtonVariant::Outlined)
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
        let refresh_btn = Button::new(
            "diagnostics-preview-refresh",
            rust_i18n::t!("common.refresh").into_owned(),
        )
        .variant(ButtonVariant::Outlined)
        .leading_icon(symbol_icon(Symbol::REFRESH))
        .loading(self.loading)
        .on_activate(move |window, cx| {
            let _ = refresh_view.update(cx, |this, cx| {
                this.reload_preview(window, cx);
            });
        });

        let export_view = cx.weak_entity();
        let export_btn = Button::filled(
            "diagnostics-preview-export",
            rust_i18n::t!("settings.maintenance.diagnostics.export_btn").into_owned(),
        )
        .leading_icon(symbol_icon(Symbol::DOWNLOAD))
        .loading(self.exporting)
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
            .child(
                div()
                    .px(px(16.0))
                    .py(px(12.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(section_switcher),
            )
            .child(Divider::horizontal())
            .child(
                div()
                    .id("diagnostics-preview-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(body),
            )
            .child(Divider::horizontal())
            .child(
                div()
                    .p(px(14.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(refresh_btn)
                    .child(copy_btn)
                    .child(export_btn),
            )
    }
}
