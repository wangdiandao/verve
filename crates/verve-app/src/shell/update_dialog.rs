//! Self-contained Material 3 Update Dialog presenting release CHANGELOG, automatic update
//! preference toggle, Skip / Remind Later / Download actions, streaming download progress,
//! and Windows NSIS installer handoff.

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, Global, Image, ImageFormat,
    InteractiveElement, IntoElement, ParentElement, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use gpui_material::theme::CornerShape;
use gpui_material::{
    Banner, BannerColors, Button, Checkbox, CheckboxState, ControlSize, Icon, IconButton, IconName,
    LogicalEdges, Scrollbar, SemanticTone, Text, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::{DomainKind, UpdateCheckResult, UpdateStage};
use verve_ui_kit::{
    CollapsibleColors, TonalPill, TonalPillTone, VerveLogoMark, WavyQuotaBar,
    editorial_collapsible, format_bytes, mono_font_family, theme_tokens,
};

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::symbol_icon;
use crate::shell::os_open;
use crate::shell::sheet_host::{ModalDialogSpec, ShellHandle};

const VERVE_ICON_PNG: &[u8] = include_bytes!("../../../../assets/verve-icon.png");

/// Returns the cached full-color Verve brand icon image (256×256 PNG).
pub fn verve_brand_icon() -> Arc<Image> {
    static ICON: OnceLock<Arc<Image>> = OnceLock::new();
    Arc::clone(
        ICON.get_or_init(|| Arc::new(Image::from_bytes(ImageFormat::Png, VERVE_ICON_PNG.to_vec()))),
    )
}

/// Optional application-level quit callback registered during desktop bootstrap so launching
/// the downloaded Windows NSIS installer can gracefully shut down Verve and release file locks.
pub struct AppQuitHandler(pub Rc<dyn Fn(&mut App)>);

impl Global for AppQuitHandler {}

/// Tracks the latest version already auto-prompted during the current process session so
/// closing and reopening the main window does not re-open a dismissed startup update dialog.
#[derive(Default)]
pub struct AutoUpdatePromptedVersion(pub Option<String>);

impl Global for AutoUpdatePromptedVersion {}

/// Returns `true` when an automatic startup check found a newer release that has neither been
/// skipped by the user nor prompted already in this session.
pub fn should_auto_prompt_update(
    latest: Option<&UpdateCheckResult>,
    stage: &UpdateStage,
    triggered_automatically: bool,
    auto_check_updates: bool,
    skipped_version: Option<&str>,
    already_prompted: Option<&str>,
) -> bool {
    if !auto_check_updates || !triggered_automatically {
        return false;
    }
    if !matches!(
        stage,
        UpdateStage::Available | UpdateStage::ReadyToInstall { .. }
    ) {
        return false;
    }
    let Some(result) = latest else {
        return false;
    };
    if !result.has_update {
        return false;
    }
    let candidate = verve_core::normalize_version_tag(&result.latest_version);
    if skipped_version.is_some_and(|s| verve_core::normalize_version_tag(s) == candidate) {
        return false;
    }
    if already_prompted.is_some_and(|p| verve_core::normalize_version_tag(p) == candidate) {
        return false;
    }
    true
}

/// Opens the centered [`UpdateDialogView`] inside the shell's [`crate::shell::ModalDialogHost`].
pub fn open_update_dialog(
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    window: &mut Window,
    cx: &mut App,
) -> Entity<UpdateDialogView> {
    let view = cx.new(|cx| UpdateDialogView::new(store, commands, shell.clone(), cx));
    let spec = ModalDialogSpec::new(
        rust_i18n::t!("update_dialog.title").into_owned(),
        view.clone().into(),
    )
    .width(px(580.0));
    shell.open_modal(spec, window, cx);
    view
}

const DOWNLOAD_SPEED_WINDOW: Duration = Duration::from_secs(3);
const MIN_DOWNLOAD_SPEED_SAMPLE_DURATION: Duration = Duration::from_millis(200);

/// High-level localized error category derived from raw `CoreError::UpdateCheck` strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateErrorCategory {
    UacCancelled,
    Checksum,
    NoAsset,
    Disk,
    Network,
    Other,
}

fn classify_update_error(raw: &str) -> UpdateErrorCategory {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("shellexecutew failed with code 5")
        || lower.contains("shellexecutew failed with code 1223")
        || lower.contains("uac")
        || lower.contains("elevation")
        || lower.contains("cancelled by the user")
        || lower.contains("canceled by the user")
        || (lower.contains("launch")
            && (lower.contains("access is denied")
                || lower.contains("code 5")
                || lower.contains("code 1223")))
    {
        return UpdateErrorCategory::UacCancelled;
    }
    if lower.contains("sha-256")
        || lower.contains("sha256")
        || lower.contains("checksum")
        || lower.contains("mismatch")
        || lower.contains("unverifiable")
    {
        return UpdateErrorCategory::Checksum;
    }
    if lower.contains("no windows nsis installer")
        || lower.contains("portable copies")
        || lower.contains("non-nsis installer")
        || lower.contains("no verified installer")
    {
        return UpdateErrorCategory::NoAsset;
    }
    if lower.contains("failed to create")
        || lower.contains("failed to write")
        || lower.contains("failed to flush")
        || lower.contains("failed to sync")
        || lower.contains("failed to finalize")
        || lower.contains("failed to reset staging")
        || lower.contains("failed to rewind staging")
        || lower.contains("not found at")
        || lower.contains("does not exist")
        || lower.contains("permission denied")
        || lower.contains("no space")
        || lower.contains("disk full")
        || lower.contains("os error 112")
        || lower.contains("os error 32")
    {
        return UpdateErrorCategory::Disk;
    }
    if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("http ")
        || lower.contains("request failed")
        || lower.contains("stream read failed")
        || lower.contains("stream ended prematurely")
        || lower.contains("failed across all routes")
        || lower.contains("connect")
        || lower.contains("dns")
        || lower.contains("tls")
        || lower.contains("ssl")
        || lower.contains("connection reset")
        || lower.contains("unexpected eof")
        || lower.contains("broken pipe")
        || lower.contains("proxy")
        || lower.contains("network")
    {
        return UpdateErrorCategory::Network;
    }
    UpdateErrorCategory::Other
}

fn localized_update_error(raw: &str) -> String {
    match classify_update_error(raw) {
        UpdateErrorCategory::UacCancelled => {
            rust_i18n::t!("update_dialog.error_uac_cancelled").into_owned()
        }
        UpdateErrorCategory::Checksum => rust_i18n::t!("update_dialog.error_checksum").into_owned(),
        UpdateErrorCategory::NoAsset => rust_i18n::t!("update_dialog.error_no_asset").into_owned(),
        UpdateErrorCategory::Disk => rust_i18n::t!("update_dialog.error_disk").into_owned(),
        UpdateErrorCategory::Network => rust_i18n::t!("update_dialog.error_network").into_owned(),
        UpdateErrorCategory::Other => rust_i18n::t!("update_dialog.error_other").into_owned(),
    }
}

fn format_eta_secs(secs: u64) -> String {
    let clamped = secs.max(1);
    if clamped < 60 {
        rust_i18n::t!("update_dialog.eta_seconds", secs = clamped).into_owned()
    } else if clamped < 3600 {
        let mins = clamped / 60;
        let rem_secs = clamped % 60;
        rust_i18n::t!("update_dialog.eta_minutes", mins = mins, secs = rem_secs).into_owned()
    } else {
        let hours = clamped / 3600;
        let mins = (clamped % 3600) / 60;
        rust_i18n::t!("update_dialog.eta_hours", hours = hours, mins = mins).into_owned()
    }
}

/// View-local sliding-window estimator computing real-time download throughput and ETA from
/// `UpdateStage::Downloading` byte progress samples without changing `verve-core`.
#[derive(Debug, Default)]
struct DownloadSpeedTracker {
    samples: VecDeque<(Instant, u64)>,
    last_bytes: u64,
    speed_bytes_per_sec: Option<u64>,
    eta_secs: Option<u64>,
}

impl DownloadSpeedTracker {
    fn reset(&mut self) {
        self.samples.clear();
        self.last_bytes = 0;
        self.speed_bytes_per_sec = None;
        self.eta_secs = None;
    }

    fn observe(&mut self, now: Instant, downloaded_bytes: u64, total_bytes: Option<u64>) {
        if downloaded_bytes < self.last_bytes {
            self.reset();
        }
        self.last_bytes = downloaded_bytes;

        if let Some((last_t, last_b)) = self.samples.back_mut()
            && *last_t == now
        {
            *last_b = downloaded_bytes;
        } else {
            self.samples.push_back((now, downloaded_bytes));
        }

        while self.samples.len() > 2
            && self
                .samples
                .front()
                .is_some_and(|(t, _)| now.saturating_duration_since(*t) > DOWNLOAD_SPEED_WINDOW)
        {
            self.samples.pop_front();
        }

        if let Some(&(first_t, first_bytes)) = self.samples.front() {
            let elapsed = now.saturating_duration_since(first_t);
            let delta = downloaded_bytes.saturating_sub(first_bytes);
            if elapsed >= MIN_DOWNLOAD_SPEED_SAMPLE_DURATION && delta > 0 {
                let speed = (delta as f64 / elapsed.as_secs_f64()).round() as u64;
                self.speed_bytes_per_sec = (speed > 0).then_some(speed);
            } else if downloaded_bytes == 0 {
                self.speed_bytes_per_sec = None;
            }
        }

        self.eta_secs = match (total_bytes, self.speed_bytes_per_sec) {
            (Some(total), Some(speed)) if total > downloaded_bytes && speed > 0 => {
                Some((total - downloaded_bytes).div_ceil(speed))
            }
            _ => None,
        };
    }

    fn formatted_metrics(&self) -> Option<String> {
        let speed = self.speed_bytes_per_sec?;
        let speed_text = format!("{}/s", format_bytes(speed));
        match self.eta_secs {
            Some(eta) => Some(format!("{speed_text} · {}", format_eta_secs(eta))),
            None => Some(speed_text),
        }
    }
}

/// Centered Material 3 dialog presenting release CHANGELOG notes and full download/install actions.
pub struct UpdateDialogView {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    changelog_scroll: ScrollHandle,
    installing_busy: bool,
    error_details_expanded: bool,
    download_tracker: DownloadSpeedTracker,
    _store_sub: Subscription,
}

impl UpdateDialogView {
    /// Creates a new [`UpdateDialogView`] subscribed to `Runtime` and `Settings` snapshot slices.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_sub = cx.subscribe(&store, |this, _, ev: &DomainChanged, cx| {
            if ev.0 == DomainKind::Runtime {
                this.sync_stage_trackers(cx);
                cx.notify();
            } else if ev.0 == DomainKind::Settings {
                cx.notify();
            }
        });
        let mut view = Self {
            store,
            commands,
            shell,
            changelog_scroll: ScrollHandle::new(),
            installing_busy: false,
            error_details_expanded: false,
            download_tracker: DownloadSpeedTracker::default(),
            _store_sub: store_sub,
        };
        view.sync_stage_trackers(cx);
        view
    }

    fn sync_stage_trackers(&mut self, cx: &Context<Self>) {
        let stage = self.store.read(cx).runtime().update.stage.clone();
        match stage {
            UpdateStage::Downloading {
                downloaded_bytes,
                total_bytes,
            } => {
                self.download_tracker
                    .observe(Instant::now(), downloaded_bytes, total_bytes);
                self.error_details_expanded = false;
            }
            UpdateStage::Failed { .. } => {
                self.download_tracker.reset();
            }
            _ => {
                self.download_tracker.reset();
                self.error_details_expanded = false;
            }
        }
    }

    /// Toggles `local.auto_check_updates` immediately from the dialog footer checkbox.
    pub fn toggle_auto_check(&self, enabled: bool) {
        self.commands.set_auto_check_updates(enabled);
    }

    /// Persists the currently offered version as skipped and closes the update dialog.
    pub fn skip_current_version(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(latest) = self.store.read(cx).runtime().update.latest.as_ref() {
            let version = latest.latest_version.clone();
            self.commands
                .set_skipped_update_version(Some(version.clone()));
            self.commands.notify_info(
                rust_i18n::t!("update_dialog.skipped_toast", version = version.as_str())
                    .into_owned(),
            );
        }
        self.shell.close_modal(window, cx);
    }

    /// Dismisses the dialog for the current session without skipping the version.
    pub fn remind_later(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.shell.close_modal(window, cx);
    }

    /// Starts downloading the matched Windows NSIS installer, or opens the GitHub Release page
    /// in the OS browser if the release has no NSIS installer asset attached.
    pub fn start_download_or_open_release(&self, window: &mut Window, cx: &mut Context<Self>) {
        let latest = self.store.read(cx).runtime().update.latest.clone();
        let Some(result) = latest else {
            return;
        };

        if result.installer_asset.is_none() {
            match os_open::open_url(&result.release_url) {
                Ok(()) => {
                    self.commands.notify_info(
                        rust_i18n::t!("update_dialog.no_installer_fallback_toast").into_owned(),
                    );
                }
                Err(err) => {
                    self.commands.notify_error(err);
                }
            }
            return;
        }

        let commands = self.commands.clone();
        window
            .spawn(cx, async move |_| {
                if let Err(err) = commands.request_download_update().await {
                    tracing::warn!(error = %err, "update installer download finished with error");
                }
            })
            .detach();
    }

    /// Cancels an active update download.
    pub fn cancel_download(&self) {
        self.commands.cancel_update_download();
    }

    /// Returns the currently formatted download throughput and ETA readout, if available.
    pub fn download_speed_eta_text(&self) -> Option<String> {
        self.download_tracker.formatted_metrics()
    }

    /// Launches the verified Windows NSIS installer and triggers a graceful app shutdown if registered.
    pub fn install_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.installing_busy {
            return;
        }
        self.installing_busy = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let res = commands.request_install_update().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.installing_busy = false;
                        cx.notify();
                    });
                    match res {
                        Ok(()) => {
                            if let Some(handler) = cx.try_global::<AppQuitHandler>() {
                                let quit = Rc::clone(&handler.0);
                                quit(cx);
                            }
                        }
                        Err(err) => {
                            commands.notify_error(localized_update_error(&err.to_string()));
                        }
                    }
                });
            })
            .detach();
    }

    fn render_changelog(&self, notes: Option<&str>, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let blocks = parse_changelog_blocks(notes);

        let mut list = div().w_full().flex().flex_col().gap(px(6.0));

        if blocks.is_empty() {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(tokens.on_surface_variant)
                    .child(rust_i18n::t!("update_dialog.changelog_empty").into_owned()),
            );
        } else {
            for block in blocks {
                let elem: AnyElement = match block {
                    ChangelogBlock::Heading(text) => div()
                        .pt(px(4.0))
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(tokens.on_surface)
                        .child(text)
                        .into_any_element(),
                    ChangelogBlock::Bullet(text) => div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(8.0))
                        .pl(px(4.0))
                        .child(
                            div()
                                .flex_none()
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .text_color(tokens.primary)
                                .child("•"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(tokens.on_surface_variant)
                                .child(text),
                        )
                        .into_any_element(),
                    ChangelogBlock::Paragraph(text) => div()
                        .text_sm()
                        .text_color(tokens.on_surface_variant)
                        .child(text)
                        .into_any_element(),
                };
                list = list.child(elem);
            }
        }

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                Text::label_medium(rust_i18n::t!("update_dialog.changelog_title").into_owned())
                    .emphasized(true)
                    .color_override(tokens.on_surface_variant),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .rounded(px(18.0))
                    .bg(tokens.surface_container_lowest)
                    .overflow_hidden()
                    .child(
                        div()
                            .id("verve-update-changelog-scroll")
                            .w_full()
                            .min_h(px(120.0))
                            .max_h(px(260.0))
                            .overflow_y_scroll()
                            .track_scroll(&self.changelog_scroll)
                            .p(px(14.0))
                            .child(list),
                    )
                    .child(Scrollbar::vertical(
                        "verve-update-changelog-scrollbar",
                        &self.changelog_scroll,
                    )),
            )
    }

    fn render_status_area(
        &self,
        stage: &UpdateStage,
        latest: Option<&UpdateCheckResult>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let tokens = theme_tokens(cx);
        match stage {
            UpdateStage::Downloading {
                downloaded_bytes,
                total_bytes,
            } => {
                let asset_name = latest
                    .and_then(|r| r.installer_asset.as_ref())
                    .map_or("Verve-setup.exe", |a| a.name.as_str());
                let download_progress_aria =
                    rust_i18n::t!("update_dialog.download_progress_aria").into_owned();
                let (progress_bar, progress_text) = match total_bytes.filter(|&t| t > 0) {
                    Some(total) => {
                        let frac = (*downloaded_bytes as f64 / total as f64).clamp(0.0, 1.0) as f32;
                        let pct = (frac * 100.0).round() as u32;
                        (
                            WavyQuotaBar::new("verve-update-progress", download_progress_aria)
                                .value(frac)
                                .wave_speed(px(18.0)),
                            format!(
                                "{} / {} ({pct}%)",
                                format_bytes(*downloaded_bytes),
                                format_bytes(total)
                            ),
                        )
                    }
                    None => (
                        WavyQuotaBar::new("verve-update-progress", download_progress_aria)
                            .wave_speed(px(18.0)),
                        format_bytes(*downloaded_bytes),
                    ),
                };

                let speed_eta_text = self.download_tracker.formatted_metrics();
                let mut status_box = div()
                    .w_full()
                    .p(px(14.0))
                    .rounded(px(16.0))
                    .bg(tokens.surface_container)
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div().flex_1().min_w_0().child(
                                    Text::body_medium(
                                        rust_i18n::t!(
                                            "update_dialog.downloading_label",
                                            name = asset_name
                                        )
                                        .into_owned(),
                                    )
                                    .emphasized(true)
                                    .truncate_to_container()
                                    .color_override(tokens.on_surface),
                                ),
                            )
                            .child(
                                div().flex_none().child(
                                    Text::label_medium(progress_text)
                                        .color_override(tokens.on_surface_variant),
                                ),
                            ),
                    )
                    .child(div().w_full().child(progress_bar));

                if let Some(metrics_text) = speed_eta_text {
                    status_box = status_box.child(
                        div().w_full().flex().justify_end().child(
                            div().id("verve-update-speed-eta").child(
                                Text::label_medium(metrics_text)
                                    .color_override(tokens.on_surface_variant),
                            ),
                        ),
                    );
                }

                Some(status_box.into_any_element())
            }
            UpdateStage::Verifying => Some(
                div()
                    .w_full()
                    .p(px(14.0))
                    .rounded(px(16.0))
                    .bg(tokens.surface_container)
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        Text::label_medium(
                            rust_i18n::t!("update_dialog.verifying_label").into_owned(),
                        )
                        .emphasized(true)
                        .color_override(tokens.on_surface),
                    )
                    .child(
                        div().w_full().child(
                            WavyQuotaBar::new(
                                "verve-update-verifying",
                                rust_i18n::t!("update_dialog.verifying_aria").into_owned(),
                            )
                            .wave_speed(px(18.0)),
                        ),
                    )
                    .into_any_element(),
            ),
            UpdateStage::ReadyToInstall { .. } => Some(
                Banner::new(
                    "verve-update-ready-banner",
                    rust_i18n::t!("update_dialog.ready_banner").into_owned(),
                )
                .tone(SemanticTone::Success)
                .shape(CornerShape::Radii([20.0; 4]))
                .colors(BannerColors {
                    container: Some(tokens.success_container),
                    title: Some(tokens.on_success_container),
                    message: Some(tokens.on_success_container),
                    icon: Some(tokens.success),
                    border: Some(gpui::transparent_black()),
                    dismiss: Some(tokens.on_success_container),
                })
                .into_any_element(),
            ),
            UpdateStage::Installing => Some(
                Banner::new(
                    "verve-update-installing-banner",
                    rust_i18n::t!("update_dialog.installing_banner").into_owned(),
                )
                .tone(SemanticTone::Info)
                .shape(CornerShape::Radii([20.0; 4]))
                .colors(BannerColors {
                    container: Some(tokens.info_container),
                    title: Some(tokens.on_info_container),
                    message: Some(tokens.on_info_container),
                    icon: Some(tokens.info),
                    border: Some(gpui::transparent_black()),
                    dismiss: Some(tokens.on_info_container),
                })
                .into_any_element(),
            ),
            UpdateStage::Failed { message } => {
                let release_url = latest
                    .map(|r| r.release_url.clone())
                    .unwrap_or_else(|| verve_core::DEFAULT_GITHUB_RELEASES_PAGE.to_owned());
                let open_cmds = self.commands.clone();
                let localized_message = localized_update_error(message);
                let weak_details = cx.weak_entity();
                let raw_detail_body = div()
                    .w_full()
                    .font_family(mono_font_family(cx))
                    .text_xs()
                    .text_color(tokens.on_surface_variant)
                    .child(message.clone());

                Some(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            Banner::new("verve-update-error-banner", localized_message)
                                .tone(SemanticTone::Danger)
                                .shape(CornerShape::Radii([20.0; 4]))
                                .colors(BannerColors {
                                    container: Some(tokens.error_container),
                                    title: Some(tokens.on_error_container),
                                    message: Some(tokens.on_error_container),
                                    icon: Some(tokens.error),
                                    border: Some(gpui::transparent_black()),
                                    dismiss: Some(tokens.on_error_container),
                                }),
                        )
                        .child(
                            editorial_collapsible(
                                "verve-update-error-details",
                                rust_i18n::t!("update_dialog.error_details_toggle").into_owned(),
                                self.error_details_expanded,
                            )
                            .content_padding(LogicalEdges::new(0.0, 14.0, 12.0, 14.0))
                            .colors(CollapsibleColors {
                                container: Some(tokens.surface_container_low),
                                title: Some(tokens.on_surface_variant),
                                icon: Some(tokens.on_surface_variant),
                                ..Default::default()
                            })
                            .on_open_change(move |open, _, cx| {
                                let _ = weak_details.update(cx, |this, cx| {
                                    this.error_details_expanded = open;
                                    cx.notify();
                                });
                            })
                            .content(raw_detail_body),
                        )
                        .child(
                            div().flex().justify_end().child(
                                Button::text(
                                    "verve-update-open-github-fallback",
                                    rust_i18n::t!("update_dialog.open_github_release").into_owned(),
                                )
                                .size(ControlSize::Small)
                                .leading_icon(symbol_icon(Symbol::OPEN_IN_NEW))
                                .on_activate(move |_, _| {
                                    if let Err(err) = os_open::open_url(&release_url) {
                                        open_cmds.notify_error(err);
                                    }
                                }),
                            ),
                        )
                        .into_any_element(),
                )
            }
            UpdateStage::Idle
            | UpdateStage::Checking
            | UpdateStage::UpToDate
            | UpdateStage::Available => None,
        }
    }
}

impl Render for UpdateDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let (update_state, auto_check_updates) = {
            let store = self.store.read(cx);
            (
                store.runtime().update.clone(),
                store.settings().local.auto_check_updates,
            )
        };
        let latest = update_state.latest.as_ref();
        let current_ver = latest
            .map(|r| r.current_version.as_str())
            .unwrap_or(env!("CARGO_PKG_VERSION"));
        let latest_ver = latest
            .map(|r| r.latest_version.as_str())
            .unwrap_or(env!("CARGO_PKG_VERSION"));
        let published_date = latest
            .and_then(|r| r.published_at.as_deref())
            .and_then(format_iso_date);

        let close_view = cx.weak_entity();
        let close_label = rust_i18n::t!("update_dialog.close_label").into_owned();
        let close_btn = Tooltip::plain(
            "verve-update-dialog-close-tooltip",
            IconButton::new(
                "verve-update-dialog-close",
                close_label.clone(),
                Icon::new(IconName::Close),
            )
            .size(ControlSize::Small)
            .on_activate(move |window, cx| {
                let _ = close_view.update(cx, |this, cx| this.remind_later(window, cx));
            }),
            close_label,
        );

        let mut meta_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(
                TonalPill::new(
                    rust_i18n::t!(
                        "update_dialog.version_transition",
                        current = current_ver,
                        latest = latest_ver
                    )
                    .into_owned(),
                )
                .tone(TonalPillTone::Primary),
            );
        if let Some(date) = published_date {
            meta_row = meta_row.child(
                Text::label_medium(
                    rust_i18n::t!("update_dialog.published_at", date = date.as_str()).into_owned(),
                )
                .color_override(tokens.on_surface_variant),
            );
        }

        let header = div()
            .w_full()
            .flex()
            .flex_row()
            .items_start()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.0))
                    .min_w_0()
                    .child(VerveLogoMark::new().size(px(40.0)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .min_w_0()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(tokens.on_surface)
                                    .child(rust_i18n::t!("update_dialog.title").into_owned()),
                            )
                            .child(meta_row),
                    ),
            )
            .child(close_btn);

        let checkbox_view = cx.weak_entity();
        let auto_check_checkbox = Checkbox::new(
            "verve-update-auto-check",
            rust_i18n::t!("update_dialog.auto_check").into_owned(),
            if auto_check_updates {
                CheckboxState::Checked
            } else {
                CheckboxState::Unchecked
            },
        )
        .on_change(move |next_state, _, cx| {
            let enabled = next_state == CheckboxState::Checked;
            let _ = checkbox_view.update(cx, |this, _| {
                this.toggle_auto_check(enabled);
            });
        });

        let buttons_row = match &update_state.stage {
            UpdateStage::Downloading { .. } | UpdateStage::Verifying => {
                let cancel_view = cx.weak_entity();
                let is_verifying = matches!(update_state.stage, UpdateStage::Verifying);
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Button::outlined(
                            "verve-update-cancel-download",
                            rust_i18n::t!("update_dialog.cancel_download").into_owned(),
                        )
                        .size(ControlSize::Small)
                        .disabled(is_verifying)
                        .on_activate(move |_, cx| {
                            let _ = cancel_view.update(cx, |this, _| this.cancel_download());
                        }),
                    )
            }
            UpdateStage::ReadyToInstall { .. } | UpdateStage::Installing => {
                let later_view = cx.weak_entity();
                let install_view = cx.weak_entity();
                let is_installing =
                    self.installing_busy || matches!(update_state.stage, UpdateStage::Installing);
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        Button::outlined(
                            "verve-update-install-later",
                            rust_i18n::t!("update_dialog.install_later").into_owned(),
                        )
                        .size(ControlSize::Small)
                        .disabled(is_installing)
                        .on_activate(move |window, cx| {
                            let _ = later_view.update(cx, |this, cx| this.remind_later(window, cx));
                        }),
                    )
                    .child(
                        Button::filled(
                            "verve-update-install-now",
                            rust_i18n::t!("update_dialog.install_now").into_owned(),
                        )
                        .size(ControlSize::Small)
                        .leading_icon(symbol_icon(Symbol::SYSTEM_UPDATE_ALT))
                        .loading(is_installing)
                        .on_activate(move |window, cx| {
                            let _ =
                                install_view.update(cx, |this, cx| this.install_now(window, cx));
                        }),
                    )
            }
            _ => {
                let skip_view = cx.weak_entity();
                let remind_view = cx.weak_entity();
                let download_view = cx.weak_entity();
                let download_label = if matches!(update_state.stage, UpdateStage::Failed { .. }) {
                    rust_i18n::t!("update_dialog.retry_download").into_owned()
                } else {
                    rust_i18n::t!("update_dialog.download_update").into_owned()
                };

                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        Button::outlined(
                            "verve-update-skip-version",
                            rust_i18n::t!("update_dialog.skip_version").into_owned(),
                        )
                        .size(ControlSize::Small)
                        .on_activate(move |window, cx| {
                            let _ = skip_view
                                .update(cx, |this, cx| this.skip_current_version(window, cx));
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Button::outlined(
                                    "verve-update-remind-later",
                                    rust_i18n::t!("update_dialog.remind_later").into_owned(),
                                )
                                .size(ControlSize::Small)
                                .on_activate(move |window, cx| {
                                    let _ = remind_view
                                        .update(cx, |this, cx| this.remind_later(window, cx));
                                }),
                            )
                            .child(
                                Button::filled("verve-update-download", download_label)
                                    .size(ControlSize::Small)
                                    .leading_icon(symbol_icon(Symbol::DOWNLOAD))
                                    .on_activate(move |window, cx| {
                                        let _ = download_view.update(cx, |this, cx| {
                                            this.start_download_or_open_release(window, cx);
                                        });
                                    }),
                            ),
                    )
            }
        };

        let footer = div()
            .w_full()
            .pt(px(8.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(auto_check_checkbox),
            )
            .child(buttons_row);

        let mut card = div()
            .id("verve-update-dialog-card")
            .w_full()
            .p(px(24.0))
            .rounded(px(28.0))
            .bg(tokens.surface_container_high)
            .text_color(tokens.on_surface)
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(header)
            .child(self.render_changelog(latest.and_then(|r| r.release_notes.as_deref()), cx));

        if let Some(status_area) = self.render_status_area(&update_state.stage, latest, cx) {
            card = card.child(status_area);
        }

        card.child(footer)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ChangelogBlock {
    Heading(String),
    Bullet(String),
    Paragraph(String),
}

fn parse_changelog_blocks(notes: Option<&str>) -> Vec<ChangelogBlock> {
    let Some(raw) = notes else {
        return Vec::new();
    };
    let mut blocks = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            let heading = clean_inline_markdown(rest.trim_start_matches('#').trim());
            if !heading.is_empty() {
                blocks.push(ChangelogBlock::Heading(heading));
            }
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            let bullet = clean_inline_markdown(rest.trim());
            if !bullet.is_empty() {
                blocks.push(ChangelogBlock::Bullet(bullet));
            }
        } else {
            blocks.push(ChangelogBlock::Paragraph(clean_inline_markdown(trimmed)));
        }
    }
    blocks
}

fn clean_inline_markdown(text: &str) -> String {
    text.replace("**", "").replace('`', "")
}

fn format_iso_date(iso: &str) -> Option<String> {
    let trimmed = iso.trim();
    if trimmed.len() >= 10
        && trimmed.as_bytes()[..10].is_ascii()
        && trimmed.as_bytes()[4] == b'-'
        && trimmed.as_bytes()[7] == b'-'
    {
        Some(trimmed[..10].to_owned())
    } else if !trimmed.is_empty() {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_markdown_changelog_blocks_and_iso_dates() {
        let blocks = parse_changelog_blocks(Some(
            "## Highlights\n- **NSIS** installer locked\n* Added `About` card\n\nPlain summary line",
        ));
        assert_eq!(
            blocks,
            vec![
                ChangelogBlock::Heading("Highlights".into()),
                ChangelogBlock::Bullet("NSIS installer locked".into()),
                ChangelogBlock::Bullet("Added About card".into()),
                ChangelogBlock::Paragraph("Plain summary line".into()),
            ]
        );
        assert_eq!(
            format_iso_date("2026-12-01T15:30:00Z").as_deref(),
            Some("2026-12-01")
        );
        assert_eq!(format_iso_date("2026-01-中").as_deref(), Some("2026-01-中"));
        assert_eq!(format_iso_date("2026-01-1é").as_deref(), Some("2026-01-1é"));
    }

    #[test]
    fn auto_prompt_gate_respects_enabled_skipped_and_session_dedup() {
        let update = UpdateCheckResult {
            current_version: "0.0.5".into(),
            latest_version: "0.1.0".into(),
            has_update: true,
            release_url: "https://github.com/wangdiandao/verve/releases/tag/v0.1.0".into(),
            release_notes: Some("notes".into()),
            published_at: None,
            installer_asset: None,
        };

        assert!(should_auto_prompt_update(
            Some(&update),
            &UpdateStage::Available,
            true,
            true,
            None,
            None,
        ));
        assert!(!should_auto_prompt_update(
            Some(&update),
            &UpdateStage::Available,
            true,
            false,
            None,
            None,
        ));
        assert!(!should_auto_prompt_update(
            Some(&update),
            &UpdateStage::Available,
            true,
            true,
            Some("v0.1.0"),
            None,
        ));
        assert!(!should_auto_prompt_update(
            Some(&update),
            &UpdateStage::Available,
            true,
            true,
            None,
            Some("0.1.0"),
        ));
        assert!(!should_auto_prompt_update(
            Some(&update),
            &UpdateStage::Available,
            false,
            true,
            None,
            None,
        ));
    }

    #[test]
    fn classifies_update_errors_into_localized_categories() {
        assert_eq!(
            classify_update_error(
                "failed to launch NSIS installer: ShellExecuteW failed with code 5"
            ),
            UpdateErrorCategory::UacCancelled
        );
        assert_eq!(
            classify_update_error("ShellExecuteW failed with code 1223"),
            UpdateErrorCategory::UacCancelled
        );
        assert_eq!(
            classify_update_error("installer SHA-256 mismatch: expected aaa, got bbb"),
            UpdateErrorCategory::Checksum
        );
        assert_eq!(
            classify_update_error("failed to write installer chunk: disk full"),
            UpdateErrorCategory::Disk
        );
        assert_eq!(
            classify_update_error("no Windows NSIS installer asset was published for this release"),
            UpdateErrorCategory::NoAsset
        );
        assert_eq!(
            classify_update_error("installer download timed out after 30s without data via direct"),
            UpdateErrorCategory::Network
        );
        assert_eq!(
            classify_update_error("unexpected custom failure"),
            UpdateErrorCategory::Other
        );

        let zh_uac = rust_i18n::t!("update_dialog.error_uac_cancelled", locale = "zh-CN");
        assert!(!zh_uac.contains("ShellExecuteW"));
        assert!(zh_uac.contains("管理员授权") || zh_uac.contains("安装程序"));

        let en_net = rust_i18n::t!("update_dialog.error_network", locale = "en-US");
        assert!(!en_net.contains("30s"));
        assert!(en_net.contains("network") || en_net.contains("timeout"));

        // Ensure runtime helper returns a non-empty localized string regardless of active locale.
        let rendered = localized_update_error("ShellExecuteW failed with code 5");
        assert!(!rendered.is_empty());
        assert!(!rendered.contains("ShellExecuteW"));
    }

    #[test]
    fn download_speed_tracker_computes_speed_eta_and_resets_on_rewind() {
        let mut tracker = DownloadSpeedTracker::default();
        let t0 = Instant::now();
        let total = Some(5 * 1024 * 1024);

        tracker.observe(t0, 0, total);
        assert!(tracker.formatted_metrics().is_none());

        // 1 MiB after 1 second -> 1 MiB/s, 4 MiB left -> 4s ETA.
        tracker.observe(t0 + Duration::from_secs(1), 1024 * 1024, total);
        assert_eq!(tracker.speed_bytes_per_sec, Some(1024 * 1024));
        assert_eq!(tracker.eta_secs, Some(4));
        let m1 = tracker
            .formatted_metrics()
            .expect("speed and ETA after 1s sample");
        assert!(m1.contains("/s"), "expected speed readout: {m1}");
        assert!(m1.contains('4'), "expected 4s ETA in readout: {m1}");

        // HTTP 200 fallback rewind to 0 bytes must reset stale speed/ETA cleanly.
        tracker.observe(t0 + Duration::from_secs(2), 0, total);
        assert_eq!(tracker.speed_bytes_per_sec, None);
        assert_eq!(tracker.eta_secs, None);
        assert!(tracker.formatted_metrics().is_none());
    }
}
