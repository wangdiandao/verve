//! Scoped 480px WebDAV snapshot history side sheet listing remote encrypted backups
//! with refresh, guarded restore, and guarded delete actions.

use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    ScrollHandle, StatefulInteractiveElement, Styled, Subscription, Window, div,
    prelude::FluentBuilder, px,
};
use gpui_material::theme::ColorRole;
use gpui_material::{
    Button, ButtonVariant, ControlSize, Scrollbar, SemanticTone, Text, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::sync::BackupMeta;
use verve_ui_kit::{
    EmptyCanvas, MorphLoader, SegmentedGroup, SegmentedRow, TonalPill, TonalPillTone, format_bytes,
    format_unix_datetime, theme_tokens,
};

use super::{editorial_secure_field, tonal_banner};
use crate::bridge::{CommandDispatcher, UiStore};
use crate::shell::nav::symbol_icon;
use crate::shell::{ConfirmDialogSpec, ShellHandle};

/// Scoped side sheet displaying remote WebDAV backup snapshots with Restore & Delete controls.
pub struct WebDavHistorySheet {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    passphrase_input: Entity<TextFieldState>,
    snapshots: Vec<BackupMeta>,
    loading: bool,
    busy_snapshot_id: Option<String>,
    undo_busy: bool,
    error_message: Option<String>,
    scroll: ScrollHandle,
    _store_sub: Subscription,
}

impl WebDavHistorySheet {
    /// Creates a [`WebDavHistorySheet`] pre-filled with the saved WebDAV passphrase and loads snapshots.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let saved_passphrase = store
            .read(cx)
            .settings()
            .local
            .webdav
            .backup_passphrase
            .clone();
        let passphrase_input = cx.new(|cx| {
            TextFieldState::new(window, cx)
                .masked(true)
                .default_value(saved_passphrase)
                .placeholder(
                    rust_i18n::t!("settings.maintenance.webdav.passphrase_placeholder")
                        .into_owned(),
                )
        });

        let store_sub = cx.observe(&store, |_, _, cx| cx.notify());
        let mut sheet = Self {
            store,
            commands,
            shell,
            passphrase_input,
            snapshots: Vec::new(),
            loading: true,
            busy_snapshot_id: None,
            undo_busy: false,
            error_message: None,
            scroll: ScrollHandle::new(),
            _store_sub: store_sub,
        };
        sheet.refresh(window, cx);
        sheet
    }

    /// Returns the currently loaded remote snapshots.
    pub fn snapshots(&self) -> &[BackupMeta] {
        &self.snapshots
    }

    /// Reloads the remote snapshot list from the WebDAV backend.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        self.error_message = None;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_webdav_list_snapshots().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.loading = false;
                        match res {
                            Ok(list) => {
                                this.snapshots = list;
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

    fn request_restore(&self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let passphrase = {
            let val = self.passphrase_input.read(cx).value().to_string();
            (!val.is_empty()).then_some(val)
        };
        let weak = cx.weak_entity();
        let restore_id = id.clone();
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!("settings.maintenance.webdav.restore_confirm_title").into_owned(),
            rust_i18n::t!(
                "settings.maintenance.webdav.restore_confirm_desc",
                id = id.as_str()
            )
            .into_owned(),
            rust_i18n::t!("settings.maintenance.webdav.history_restore_btn").into_owned(),
            move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.execute_restore(restore_id.clone(), passphrase.clone(), window, cx);
                });
            },
        )
        .destructive(true);
        self.shell.open_confirm(spec, window, cx);
    }

    fn execute_restore(
        &mut self,
        id: String,
        passphrase: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy_snapshot_id = Some(id.clone());
        self.error_message = None;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands
                    .request_webdav_restore_snapshot(id.clone(), passphrase)
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.busy_snapshot_id = None;
                        match res {
                            Ok(()) => {
                                this.commands.notify_info(
                                    rust_i18n::t!(
                                        "settings.maintenance.webdav.history_restored_toast",
                                        id = id.as_str()
                                    )
                                    .into_owned(),
                                );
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

    fn request_delete(&self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let delete_id = id.clone();
        let spec = ConfirmDialogSpec::new(
            rust_i18n::t!("settings.maintenance.webdav.delete_confirm_title").into_owned(),
            rust_i18n::t!(
                "settings.maintenance.webdav.delete_confirm_desc",
                id = id.as_str()
            )
            .into_owned(),
            rust_i18n::t!("settings.maintenance.webdav.history_delete_btn").into_owned(),
            move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.execute_delete(delete_id.clone(), window, cx);
                });
            },
        )
        .destructive(true);
        self.shell.open_confirm(spec, window, cx);
    }

    fn execute_delete(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.busy_snapshot_id = Some(id.clone());
        self.error_message = None;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_webdav_delete_snapshot(id.clone()).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.busy_snapshot_id = None;
                        match res {
                            Ok(()) => {
                                this.snapshots.retain(|s| s.id != id);
                                this.commands.notify_info(
                                    rust_i18n::t!(
                                        "settings.maintenance.webdav.history_deleted_toast",
                                        id = id.as_str()
                                    )
                                    .into_owned(),
                                );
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
    fn execute_undo_restore(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.undo_busy {
            return;
        }
        self.undo_busy = true;
        self.error_message = None;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_restore_local_safety_snapshot(id).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.undo_busy = false;
                        match res {
                            Ok(()) => {
                                this.commands.notify_info(
                                    rust_i18n::t!(
                                        "settings.maintenance.safety_snapshots.undo_done_toast"
                                    )
                                    .into_owned(),
                                );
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
}

impl Render for WebDavHistorySheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let undo_snapshot = self
            .store
            .read(cx)
            .runtime()
            .latest_undo_restore_snapshot
            .clone();
        let refresh_view = cx.weak_entity();
        let refresh_busy = self.loading;
        let refresh_btn = Button::tonal(
            "webdav-history-refresh",
            rust_i18n::t!("common.refresh").into_owned(),
        )
        .size(ControlSize::Small)
        .leading_icon(symbol_icon(Symbol::REFRESH))
        .loading(refresh_busy)
        .on_activate(move |window, cx| {
            let _ = refresh_view.update(cx, |this, cx| {
                this.refresh(window, cx);
            });
        });

        let header = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                TonalPill::new(
                    rust_i18n::t!(
                        "settings.maintenance.webdav.history_count",
                        count = self.snapshots.len()
                    )
                    .into_owned(),
                )
                .tone(TonalPillTone::Secondary),
            )
            .child(refresh_btn);

        let passphrase_field = editorial_secure_field(
            "webdav-history-passphrase",
            rust_i18n::t!("settings.maintenance.webdav.history_passphrase_label").into_owned(),
            &self.passphrase_input,
            &tokens,
        );

        let list_body = if self.loading && self.snapshots.is_empty() {
            div()
                .flex_1()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    MorphLoader::new(
                        "webdav-history-center-loader",
                        rust_i18n::t!("common.refresh").into_owned(),
                    )
                    .size(px(48.0))
                    .contained(true),
                )
                .into_any_element()
        } else if self.snapshots.is_empty() {
            EmptyCanvas::new(
                rust_i18n::t!("settings.maintenance.webdav.history_empty").into_owned(),
            )
            .icon(symbol_icon(Symbol::CLOUD_QUEUE).size(px(28.0)))
            .into_any_element()
        } else {
            let mut group = SegmentedGroup::new();

            for (idx, meta) in self.snapshots.iter().enumerate() {
                let is_busy = self.busy_snapshot_id.as_deref() == Some(meta.id.as_str());
                let created_str = if meta.created_at_unix_secs > 0 {
                    format_unix_datetime(meta.created_at_unix_secs as i64)
                } else {
                    rust_i18n::t!("common.none").into_owned()
                };
                let size_str = format_bytes(meta.size_bytes);
                let short_sha = short_checksum_prefix(&meta.checksum_sha256);

                let restore_view = cx.weak_entity();
                let restore_id = meta.id.clone();
                let restore_btn = Button::new(
                    format!("webdav-snapshot-restore-{idx}"),
                    rust_i18n::t!("settings.maintenance.webdav.history_restore_btn").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::FilledTonal)
                .leading_icon(symbol_icon(Symbol::DOWNLOAD))
                .loading(is_busy)
                .on_activate(move |window, cx| {
                    let _ = restore_view.update(cx, |this, cx| {
                        this.request_restore(restore_id.clone(), window, cx);
                    });
                });

                let delete_view = cx.weak_entity();
                let delete_id = meta.id.clone();
                let delete_btn = Button::tonal(
                    format!("webdav-snapshot-delete-{idx}"),
                    rust_i18n::t!("settings.maintenance.webdav.history_delete_btn").into_owned(),
                )
                .size(ControlSize::Small)
                .tone(SemanticTone::Danger)
                .leading_icon(symbol_icon(Symbol::DELETE))
                .disabled(is_busy)
                .on_activate(move |window, cx| {
                    let _ = delete_view.update(cx, |this, cx| {
                        this.request_delete(delete_id.clone(), window, cx);
                    });
                });

                let mut meta_pills = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(TonalPill::new(created_str).tone(TonalPillTone::Neutral))
                    .child(TonalPill::new(size_str).tone(TonalPillTone::Secondary));
                if verve_core::sync::is_auto_snapshot_id(&meta.id) {
                    meta_pills = meta_pills.child(
                        div().id(format!("webdav-snapshot-auto-{idx}")).child(
                            TonalPill::new(
                                rust_i18n::t!("settings.maintenance.webdav.snapshot_auto_badge")
                                    .into_owned(),
                            )
                            .tone(TonalPillTone::Secondary),
                        ),
                    );
                }
                if !short_sha.is_empty() {
                    meta_pills = meta_pills
                        .child(TonalPill::new(short_sha.to_owned()).tone(TonalPillTone::Neutral));
                }

                group = group.row(
                    SegmentedRow::new().child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                Text::title_small(meta.id.clone())
                                    .emphasized(true)
                                    .color(ColorRole::OnSurface),
                            )
                            .child(meta_pills)
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(restore_btn)
                                    .child(delete_btn),
                            ),
                    ),
                );
            }

            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    div()
                        .id("webdav-history-list")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .child(group),
                )
                .child(Scrollbar::vertical(
                    "webdav-history-scrollbar",
                    &self.scroll,
                ))
                .into_any_element()
        };

        let undo_banner = undo_snapshot.map(|snap| {
            let undo_view = cx.weak_entity();
            let snap_id = snap.id;
            let undo_btn = Button::tonal(
                "webdav-history-undo-restore",
                rust_i18n::t!("settings.maintenance.safety_snapshots.undo_btn").into_owned(),
            )
            .size(ControlSize::Small)
            .leading_icon(symbol_icon(Symbol::UNDO))
            .loading(self.undo_busy)
            .on_activate(move |window, cx| {
                let _ = undo_view.update(cx, |this, cx| {
                    this.execute_undo_restore(snap_id.clone(), window, cx);
                });
            });
            let time_str = format_unix_datetime(snap.created_at_unix_secs as i64);
            tonal_banner(
                "webdav-history-undo-banner",
                rust_i18n::t!(
                    "settings.maintenance.safety_snapshots.undo_ready_banner",
                    time = time_str.as_str()
                )
                .into_owned(),
                SemanticTone::Info,
            )
            .icon(symbol_icon(Symbol::HISTORY))
            .actions_content(undo_btn)
        });

        div()
            .id("settings-webdav-history-sheet")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(header)
            .when_some(undo_banner, |el, banner| el.child(banner))
            .child(SegmentedGroup::new().row(SegmentedRow::new().child(passphrase_field)))
            .when_some(self.error_message.clone(), |el, msg| {
                el.child(
                    tonal_banner("webdav-history-error", msg, SemanticTone::Danger)
                        .icon(symbol_icon(Symbol::ERROR)),
                )
            })
            .child(list_body)
    }
}

fn short_checksum_prefix(checksum: &str) -> &str {
    checksum
        .char_indices()
        .nth(8)
        .map_or(checksum, |(idx, _)| &checksum[..idx])
}

#[cfg(test)]
mod tests {
    use super::short_checksum_prefix;

    #[test]
    fn short_checksum_prefix_handles_ascii_and_non_ascii_safely() {
        assert_eq!(short_checksum_prefix("abcdef0123456789"), "abcdef01");
        assert_eq!(short_checksum_prefix("short"), "short");
        assert_eq!(short_checksum_prefix("中中中"), "中中中");
        assert_eq!(
            short_checksum_prefix("一二三四五六七八九十"),
            "一二三四五六七八"
        );
    }
}
