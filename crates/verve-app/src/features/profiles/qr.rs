//! Local subscription QR import and deliberate, in-memory sharing.
use super::{
    ProfilesView,
    qr_codec::{self, Matrix, QrError, Subscription},
};
use crate::{
    bridge::CommandDispatcher,
    shell::{ConfirmDialogSpec, ShellHandle, SideSheetSpec, nav::symbol_icon},
};
use gpui::{
    AppContext, Bounds, Context, InteractiveElement, IntoElement, ParentElement, PathPromptOptions,
    Render, Styled, Window, canvas, div, fill, point, px, rgb, size,
};
use gpui_material::{ControlSize, IconButton, Tooltip};
use gpui_material_symbols::Symbol;
use rust_i18n::t;
use std::rc::Rc;

impl ProfilesView {
    pub(super) fn qr_picker(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let weak = cx.weak_entity();
        let label = t!("profiles.qr.scan").into_owned();
        Tooltip::plain(
            "profiles-qr-tip",
            IconButton::new(
                "profiles-qr-import",
                label.clone(),
                symbol_icon(Symbol::QR_CODE_SCANNER),
            )
            .size(ControlSize::Small)
            .disabled(self.importing_url || self.scanning_qr)
            .on_activate(move |window, cx| {
                let _ = weak.update(cx, |this, cx| this.choose_qr(window, cx));
            }),
            label,
        )
    }

    fn choose_qr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scanning_qr || self.importing_url {
            return;
        }
        self.scanning_qr = true;
        cx.notify();
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let weak = cx.weak_entity();
        let tokio = self.commands.tokio_handle().clone();
        window
            .spawn(cx, async move |cx| {
                let result = match receiver.await {
                    Ok(Ok(Some(paths))) if paths.len() == 1 => Some(
                        tokio
                            .spawn_blocking(move || qr_codec::decode(&paths[0]))
                            .await
                            .unwrap_or(Err(QrError::Image)),
                    ),
                    Ok(Ok(_)) => None,
                    _ => Some(Err(QrError::Image)),
                };
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.scanning_qr = false;
                        cx.notify();
                        match result {
                            None => (),
                            Some(Ok(sub)) => this.preview_qr(sub, window, cx),
                            Some(Err(error)) => this.commands.notify_error(
                                match error {
                                    QrError::Image => t!("profiles.qr.image"),
                                    QrError::TooLarge => t!("profiles.qr.large"),
                                    QrError::Missing => t!("profiles.qr.missing"),
                                    QrError::Multiple => t!("profiles.qr.multiple"),
                                    QrError::Invalid => t!("profiles.qr.invalid"),
                                }
                                .into_owned(),
                            ),
                        }
                    });
                });
            })
            .detach();
    }

    fn preview_qr(&self, sub: Subscription, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        self.shell.open_confirm(
            ConfirmDialogSpec::new(
                t!("profiles.qr.preview").into_owned(),
                sub.origin,
                t!("common.import").into_owned(),
                move |window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.submit_subscription(&sub.raw, false, window, cx);
                    });
                },
            ),
            window,
            cx,
        );
    }
}

pub(super) fn share_button(
    shell: ShellHandle,
    commands: CommandDispatcher,
    url: String,
) -> impl IntoElement {
    let label = t!("profiles.qr.share").into_owned();
    Tooltip::plain(
        "profile-qr-share-tip",
        IconButton::new(
            "profile-qr-share",
            label.clone(),
            symbol_icon(Symbol::QR_CODE),
        )
        .size(ControlSize::ExtraSmall)
        .on_activate(move |window, cx| {
            let target = shell.clone();
            let commands = commands.clone();
            let url = url.clone();
            shell.open_confirm(
                ConfirmDialogSpec::new(
                    t!("profiles.qr.share").into_owned(),
                    t!("profiles.qr.warning").into_owned(),
                    t!("profiles.qr.show").into_owned(),
                    move |window, cx| match qr_codec::encode(&url) {
                        Ok(matrix) => {
                            let view = cx.new(|_| QrView(Rc::new(matrix)));
                            target.open_sheet(
                                SideSheetSpec::new(
                                    t!("profiles.qr.title").into_owned(),
                                    view.into(),
                                )
                                .width(px(500.)),
                                window,
                                cx,
                            );
                        }
                        Err(QrError::TooLarge) => {
                            commands.notify_error(t!("profiles.qr.large").into_owned())
                        }
                        Err(_) => commands.notify_error(t!("profiles.qr.failed").into_owned()),
                    },
                ),
                window,
                cx,
            );
        }),
        label,
    )
}

struct QrView(Rc<Matrix>);

impl Render for QrView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let matrix = self.0.clone();
        div().id("profile-qr-matrix").size_full().child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    // Snap modules to physical pixels and keep four white modules on each side.
                    let scale = window.scale_factor();
                    let width = f32::from(bounds.size.width) * scale;
                    let height = f32::from(bounds.size.height) * scale;
                    let step = (width.min(height) / (matrix.width + 8) as f32).floor();
                    if step < 1. {
                        return;
                    }
                    let side = step * (matrix.width + 8) as f32;
                    let x = (f32::from(bounds.origin.x) * scale + (width - side) * 0.5).round();
                    let y = (f32::from(bounds.origin.y) * scale + (height - side) * 0.5).round();
                    let at = |col: usize, row: usize| {
                        point(
                            px((x + step * col as f32) / scale),
                            px((y + step * row as f32) / scale),
                        )
                    };
                    let edge = px(side / scale);
                    window.paint_quad(fill(Bounds::new(at(0, 0), size(edge, edge)), rgb(0xffffff)));
                    for (row, modules) in matrix.dark.chunks_exact(matrix.width).enumerate() {
                        let mut col = 0;
                        while col < modules.len() {
                            if !modules[col] {
                                col += 1;
                                continue;
                            }
                            let start = col;
                            while col < modules.len() && modules[col] {
                                col += 1;
                            }
                            let rect = Bounds::new(
                                at(start + 4, row + 4),
                                size(px(step * (col - start) as f32 / scale), px(step / scale)),
                            );
                            window.paint_quad(fill(rect, rgb(0)));
                        }
                    }
                },
            )
            .size_full(),
        )
    }
}
