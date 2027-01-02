//! Explicit, user-approved compatibility checks on a separate Mihomo process.
use crate::features::settings::SettingsView;
use crate::shell::ConfirmDialogSpec;
use gpui::{App, Context, IntoElement, ParentElement, Styled, Window, div, px};
use gpui_material::{Button, ControlSize};
use rust_i18n::t;
use std::path::PathBuf;
use verve_core::kernel_compatibility::{Check, Report};
use verve_ui_kit::{TonalPill, TonalPillTone};

impl SettingsView {
    pub(super) fn kernel_candidate(&self, cx: &App) -> Option<PathBuf> {
        let raw = self
            .kernel
            .inputs
            .as_ref()?
            .mihomo_binary_path
            .read(cx)
            .value();
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
    }

    pub(super) fn can_apply_candidate(&self, cx: &App) -> bool {
        self.kernel_candidate(cx).is_none_or(|path| {
            self.kernel
                .compatibility
                .as_ref()
                .is_some_and(|r| r.path() == path && r.can_apply())
        })
    }

    pub(super) fn compatibility_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let weak = cx.weak_entity();
        Button::tonal(
            "kernel-check",
            t!("settings.kernel.compat_check").into_owned(),
        )
        .size(ControlSize::Small)
        .loading(self.kernel.checking)
        .disabled(self.kernel.binary_path_saving || self.kernel.checking)
        .on_activate(move |window, cx| {
            let _ = weak.update(cx, |view, cx| view.confirm_check(window, cx));
        })
    }

    fn confirm_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.kernel_candidate(cx);
        let path = draft
            .clone()
            .or_else(|| verve_core::resolve_mihomo_binary(None).into_path());
        let Some(path) = path.filter(|p| p.is_absolute() && p.is_file()) else {
            self.kernel.binary_path_error = Some(t!("settings.kernel.compat_path").into_owned());
            cx.notify();
            return;
        };
        let weak = cx.weak_entity();
        self.shell.open_confirm(
            ConfirmDialogSpec::new(
                t!("settings.kernel.compat_confirm").into_owned(),
                format!(
                    "{}\n\n{}",
                    t!("settings.kernel.compat_trust"),
                    path.display()
                ),
                t!("settings.kernel.compat_run").into_owned(),
                move |window, cx| {
                    let _ = weak.update(cx, |view, cx| {
                        if view.kernel_candidate(cx) != draft
                            || view.kernel.checking
                            || view.kernel.binary_path_saving
                        {
                            return;
                        }
                        view.start_check(path.clone(), draft.clone(), window, cx);
                    });
                },
            ),
            window,
            cx,
        );
    }

    fn start_check(
        &mut self,
        path: PathBuf,
        draft: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.kernel.checking = true;
        self.kernel.compatibility = None;
        self.kernel.binary_path_error = None;
        cx.notify();
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = commands.check_mihomo(path).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |view, cx| {
                        view.kernel.checking = false;
                        if view.kernel_candidate(cx) == draft {
                            match result {
                                Ok(report) => view.kernel.compatibility = Some(report),
                                Err(_) => {
                                    view.kernel.binary_path_error =
                                        Some(t!("settings.kernel.compat_error").into_owned())
                                }
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    pub(super) fn save_kernel_candidate(
        &mut self,
        target: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.kernel.checking || self.kernel.binary_path_saving {
            return;
        }
        let before = self.kernel_candidate(cx);
        let report = if let Some(path) = target.as_ref() {
            let Some(report) = self
                .kernel
                .compatibility
                .as_ref()
                .filter(|r| r.path() == path && r.can_apply())
            else {
                self.kernel.binary_path_error =
                    Some(t!("settings.kernel.compat_required").into_owned());
                cx.notify();
                return;
            };
            Some(report.clone())
        } else {
            None
        };
        self.kernel.binary_path_saving = true;
        self.kernel.binary_path_error = None;
        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        cx.notify();
        window
            .spawn(cx, async move |cx| {
                let result = commands.apply_mihomo(report).await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |view, cx| {
                        view.kernel.binary_path_saving = false;
                        if view.kernel_candidate(cx) == before {
                            match result {
                                Ok(()) => {
                                    if target.is_none() {
                                        view.kernel.compatibility = None;
                                    }
                                    if let Some(inputs) = view.kernel.inputs.as_ref() {
                                        let saved = target
                                            .map(|p| p.display().to_string())
                                            .unwrap_or_default();
                                        inputs
                                            .mihomo_binary_path
                                            .update(cx, |s, cx| s.set_value(saved, window, cx));
                                    }
                                    view.kernel.dirty.mihomo_binary_path = false;
                                    view.commands
                                        .notify_info(t!("settings.saved_toast").into_owned());
                                }
                                Err(error) => {
                                    view.kernel.compatibility = None;
                                    let message = crate::i18n::localize_core_error(&error);
                                    view.kernel.binary_path_error = Some(message.clone());
                                    view.commands.notify_error(message);
                                }
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }
}

pub(super) fn summary(report: &Report) -> impl IntoElement + use<> {
    let (label, tone) = if !report.can_apply() {
        (t!("settings.kernel.compat_failed"), TonalPillTone::Error)
    } else if report.results().iter().all(|(_, passed)| *passed) {
        (t!("settings.kernel.compat_pass"), TonalPillTone::Success)
    } else {
        (t!("settings.kernel.compat_limited"), TonalPillTone::Warning)
    };
    let mut row = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(TonalPill::new(label.into_owned()).tone(tone));
    if let Some(version) = report.version() {
        row = row.child(TonalPill::new(version.to_owned()).tone(TonalPillTone::Neutral));
    }
    for (check, passed) in report.results() {
        let label = match check {
            Check::Controller => t!("settings.kernel.compat_controller"),
            Check::Validate => t!("settings.kernel.compat_validate"),
            Check::Reload => t!("settings.kernel.compat_reload"),
            Check::Select => t!("settings.kernel.compat_select"),
            Check::Rules => t!("settings.kernel.compat_rules"),
            Check::Providers => t!("settings.kernel.compat_providers"),
            Check::Connections => t!("settings.kernel.compat_connections"),
            Check::Dns => t!("settings.kernel.compat_dns"),
        };
        let (mark, tone) = if *passed {
            ("✓", TonalPillTone::Success)
        } else {
            ("×", TonalPillTone::Error)
        };
        row = row.child(TonalPill::new(format!("{mark} {label}")).tone(tone));
    }
    row
}
