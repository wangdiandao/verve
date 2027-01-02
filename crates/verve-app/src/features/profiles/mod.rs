//! Profiles feature slice: Concept C ("Editorial Sanctuary") Material 3 Expressive page with
//! a full-width pill subscription import bar (supporting `http(s)://` and `clash://` /
//! `clash-verge://` deep-links), `SegmentedGroup` / `SegmentedRow` profile rows with animated
//! `WavyQuotaBar` progress, floating side sheets, and a contextual bottom `FloatingActionDock`.

mod card;
mod detail_sheet;
pub mod editor_sheet;
mod history_sheet;
pub mod import_sheet;
mod local_file;
pub mod meta_sheet;
mod network_sheet;
mod preview_sheet;
mod qr;
pub mod qr_codec;
mod source_sheet;
mod substore;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext, ClipboardItem, Context, Entity, ExternalPaths, InteractiveElement,
    IntoElement, ParentElement, Render, ScrollHandle, StatefulInteractiveElement, Styled,
    Subscription, Window, div, px,
};
use gpui_material::theme::{ColorRole, CornerShape};
use gpui_material::{
    Banner, BannerColors, Button, ButtonVariant, ControlSize, IconButton, Scrollbar, SearchBar,
    SearchStyle, SemanticTone, Text, TextFieldColorOverrides, TextFieldColors, TextFieldEvent,
    TextFieldState, Tooltip,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{ProfileSource, ProfileUsage};
use verve_core::{
    DomainKind, OverrideTarget, ProfilesSlice, append_clash_flag_param,
    is_share_links_subscription_error, parse_deep_link_import_url,
};
use verve_ui_kit::{
    DockDivider, EmptyCanvas, FloatingActionDock, PageCanvas, SegmentedGroup, ToolbarExitDirection,
    ToolbarScrollBehavior, ToolbarScrollState, theme_tokens,
};

pub use editor_sheet::{
    OverrideWorkbenchScope, OverrideWorkbenchSheet, OverrideWorkbenchTab,
    STARTER_JS_SCRIPT_TEMPLATE, STARTER_MERGE_YAML_TEMPLATE, WorkbenchPanelTab,
    map_compile_diagnostics, open_file_in_os_editor,
};
pub use import_sheet::{
    DEFAULT_LOCAL_YAML_TEMPLATE, LocalImportMode, MAX_IMPORT_FILE_BYTES, NewLocalProfileSheet,
};
pub use meta_sheet::{
    MAX_SUBSCRIPTION_TIMEOUT_SECS, MIN_SUBSCRIPTION_TIMEOUT_SECS, ParsedProfileMeta,
    ProfileMetaFormError, ProfileMetaSheet, parse_profile_meta_form,
};

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore, apply_remote_import_feedback};
use crate::features::profile_metrics::{compute_quota_summary, current_unix_secs};
use crate::shell::nav::{RouteId, symbol_icon, symbol_icon_filled};
use crate::shell::sheet_host::{ConfirmDialogSpec, ShellHandle, SideSheetSpec};

use detail_sheet::ProfileDetailSheet;

const EXPIRING_SOON_WINDOW_SECS: i64 = 7 * 86_400;
const LOCAL_SHEET_WIDTH_PX: f32 = 480.0;
const META_SHEET_WIDTH_PX: f32 = 460.0;
const DETAIL_SHEET_WIDTH_PX: f32 = 440.0;
const WORKBENCH_SHEET_WIDTH_PX: f32 = 720.0;
const PROFILE_HIGHLIGHT_DURATION: Duration = Duration::from_secs(3);

/// Extracts the first `.yaml` or `.yml` file path (case-insensitive) from dropped external paths.
#[must_use]
pub fn extract_dropped_yaml_path(paths: &[PathBuf]) -> Option<PathBuf> {
    paths.iter().find_map(|path| {
        let is_yaml = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml"));
        is_yaml.then(|| path.clone())
    })
}

/// Computes a reordered profile ID list by moving the entry at `idx` by `delta` (`-1` or `+1`).
///
/// Returns `None` when `idx` or `idx + delta` is out of bounds or `delta == 0`.
#[must_use]
pub fn reorder_profile_ids(ids: &[String], idx: usize, delta: isize) -> Option<Vec<String>> {
    if delta == 0 || idx >= ids.len() {
        return None;
    }
    let target = idx.checked_add_signed(delta)?;
    if target >= ids.len() {
        return None;
    }
    let mut next = ids.to_vec();
    next.swap(idx, target);
    Some(next)
}

/// Subscription expiration classification relative to the current Unix timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpirationStatus {
    /// Subscription does not specify an expiration timestamp (or non-positive sentinel).
    Never,
    /// Subscription expires later than the imminent-expiry warning window.
    Valid,
    /// Subscription expires within 7 days (`0 <= expire - now <= 7 days`).
    ExpiringSoon,
    /// Subscription expiration timestamp is strictly in the past (`expire < now`).
    Expired,
}

/// Returns `true` when `url` is a non-empty `http://` or `https://` URL with a non-empty authority.
pub fn is_valid_subscription_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &trimmed["https://".len()..]
    } else if lower.starts_with("http://") {
        &trimmed["http://".len()..]
    } else {
        return false;
    };
    !rest.trim().is_empty() && !rest.chars().any(char::is_whitespace)
}

/// Extracts only the host (and optional port) from a subscription URL so secret query tokens
/// or path credentials are never rendered in plaintext on profile cards.
#[must_use]
pub fn redact_subscription_host(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme);
    // Strip optional userinfo (`user:pass@host`) if present.
    let host_part = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host_part.is_empty() {
        "***".to_owned()
    } else {
        host_part.to_owned()
    }
}

/// Redacts embedded userinfo (`user:pass@`) and query/fragment parameters (`?token=...`) from a
/// subscription URL while keeping scheme, host, and path recognizable for detail inspection.
#[must_use]
pub fn redact_subscription_url(url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(url)
        && matches!(parsed.scheme(), "http" | "https")
        && parsed.path().contains("/download/")
    {
        return format!("{}/***", parsed.origin().ascii_serialization());
    }
    verve_ui_kit::redact_url(url)
}

/// Computes the clamped traffic quota usage fraction in `0.0..=1.0`.
///
/// Returns `None` when `usage.total_bytes` is `None` or `Some(0)` (unlimited/unspecified quota).
pub fn compute_quota_fraction(usage: &ProfileUsage) -> Option<f32> {
    compute_quota_summary(usage).progress
}

/// Classifies an optional subscription expiration timestamp against `now_unix_secs`.
///
/// Non-positive timestamps (including `Some(0)`) classify as [`ExpirationStatus::Never`],
/// matching [`crate::features::profile_metrics::resolve_profile_expiry`].
pub const fn classify_expiration(
    expire_unix_secs: Option<i64>,
    now_unix_secs: i64,
) -> ExpirationStatus {
    match expire_unix_secs {
        None => ExpirationStatus::Never,
        Some(expire) if expire <= 0 => ExpirationStatus::Never,
        Some(expire) if expire < now_unix_secs => ExpirationStatus::Expired,
        Some(expire) if expire.saturating_sub(now_unix_secs) <= EXPIRING_SOON_WINDOW_SECS => {
            ExpirationStatus::ExpiringSoon
        }
        Some(_) => ExpirationStatus::Valid,
    }
}

/// Formats a positive auto-update interval (in minutes) into a compact pill label (e.g. `60m`, `24h`).
pub fn format_update_interval(mins: u32) -> String {
    if mins >= 120 && mins.is_multiple_of(60) {
        format!("{}h", mins / 60)
    } else {
        format!("{mins}m")
    }
}

pub(super) fn quota_tone(fraction: f32) -> SemanticTone {
    if fraction >= 0.95 {
        SemanticTone::Danger
    } else if fraction >= 0.80 {
        SemanticTone::Warning
    } else {
        SemanticTone::Default
    }
}

/// Vertical feature view managing remote subscriptions, local YAML profiles, activation,
/// traffic quotas, expiration metadata, and scoped inspection/import drawers.
pub struct ProfilesView {
    store: Entity<UiStore>,
    pub(super) commands: CommandDispatcher,
    shell: ShellHandle,
    scroll: ScrollHandle,
    dock_scroll_state: Entity<ToolbarScrollState>,
    url_input: Option<Entity<TextFieldState>>,
    return_focus: Option<gpui::FocusHandle>,
    url_has_text: bool,
    url_error: Option<String>,
    share_link_retry_url: Option<String>,
    importing_url: bool,
    scanning_qr: bool,
    refreshing_all: bool,
    pending_refresh_ids: HashSet<String>,
    pub(super) highlighted_profile_id: Option<String>,
    highlight_epoch: u64,
    _url_input_sub: Option<Subscription>,
    _store_sub: Subscription,
}

impl ProfilesView {
    /// Creates a new [`ProfilesView`] bound to `store`, `commands`, and `shell`.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        let store_sub = cx.subscribe(&store, |_, _, ev: &DomainChanged, cx| {
            if matches!(
                ev.0,
                DomainKind::Profiles | DomainKind::Runtime | DomainKind::Settings
            ) {
                cx.notify();
            }
        });
        let dock_scroll_state = cx.new(|_| ToolbarScrollState::new());
        Self {
            store,
            commands,
            shell,
            scroll: ScrollHandle::new(),
            dock_scroll_state,
            url_input: None,
            return_focus: None,
            url_has_text: false,
            url_error: None,
            share_link_retry_url: None,
            importing_url: false,
            scanning_qr: false,
            refreshing_all: false,
            pending_refresh_ids: HashSet::new(),
            highlighted_profile_id: None,
            highlight_epoch: 0,
            _url_input_sub: None,
            _store_sub: store_sub,
        }
    }

    /// Returns the currently highlighted profile ID (after import, deep-link, or duplicate focus).
    pub fn highlighted_profile_id(&self) -> Option<&str> {
        self.highlighted_profile_id.as_deref()
    }

    /// Highlights the profile card for `profile_id` and automatically clears the highlight after
    /// a brief interval.
    pub fn focus_profile(&mut self, profile_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.highlight_epoch = self.highlight_epoch.wrapping_add(1);
        let epoch = self.highlight_epoch;
        self.highlighted_profile_id = Some(profile_id.to_owned());
        cx.notify();

        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                cx.background_executor()
                    .timer(PROFILE_HIGHLIGHT_DURATION)
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if this.highlight_epoch == epoch {
                            this.highlighted_profile_id = None;
                            cx.notify();
                        }
                    });
                });
            })
            .detach();
    }

    /// Returns `true` while a remote subscription URL or deep-link import is in flight.
    pub const fn is_importing_url(&self) -> bool {
        self.importing_url
    }

    /// Returns `true` while a batch "Update All" remote refresh is in progress.
    pub const fn is_refreshing_all(&self) -> bool {
        self.refreshing_all
    }

    /// Returns `true` while `profile_id` has an in-flight subscription refresh.
    #[must_use]
    pub fn is_profile_refreshing(&self, profile_id: &str, cx: &App) -> bool {
        self.is_profile_refreshing_in_slice(profile_id, self.store.read(cx).profiles())
    }

    pub(super) fn is_profile_refreshing_in_slice(
        &self,
        profile_id: &str,
        profiles: &ProfilesSlice,
    ) -> bool {
        self.pending_refresh_ids.contains(profile_id)
            || profiles.refreshing_profile_ids.contains(profile_id)
    }

    /// Refreshes remote profile `profile_id` asynchronously, suppressing duplicate triggers
    /// while a refresh for that profile is already in flight.
    pub fn refresh_profile(
        &mut self,
        profile_id: impl Into<String>,
        profile_name: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let profile_id = profile_id.into();
        if self.is_profile_refreshing_in_slice(&profile_id, self.store.read(cx).profiles()) {
            return false;
        }

        self.pending_refresh_ids.insert(profile_id.clone());
        cx.notify();

        let commands = self.commands.clone();
        let store = self.store.clone();
        let profile_name = profile_name.into();
        commands.notify_info(
            rust_i18n::t!("profiles.refreshing_toast", name = profile_name).into_owned(),
        );
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = commands.request_refresh_profile(profile_id.clone()).await;
                let _ = cx.update(|_, cx| {
                    store.update(cx, |s, cx| s.sync_from_snapshot(cx));
                    let _ = weak.update(cx, |this, cx| {
                        this.pending_refresh_ids.remove(&profile_id);
                        cx.notify();
                    });
                    match result {
                        Ok(_) => {
                            let not_modified = store
                                .read(cx)
                                .profiles()
                                .last_fetch_diagnostics
                                .get(&profile_id)
                                .is_some_and(|diag| diag.not_modified);
                            if not_modified {
                                commands.notify_info(
                                    rust_i18n::t!(
                                        "profiles.refresh_not_modified_toast",
                                        name = profile_name
                                    )
                                    .into_owned(),
                                );
                            }
                        }
                        Err(err) => {
                            commands.notify_core_error(&err);
                        }
                    }
                });
            })
            .detach();
        true
    }

    /// Copies the remote subscription URL of `profile_id` to the system clipboard and emits a toast.
    pub fn copy_profile_url(&self, profile_id: &str, cx: &mut Context<Self>) -> bool {
        let url = self
            .store
            .read(cx)
            .profiles()
            .profiles
            .iter()
            .find(|p| p.id == profile_id)
            .and_then(|p| match &p.source {
                ProfileSource::Remote { url, .. } => Some(url.clone()),
                ProfileSource::Local => None,
            });
        let Some(url) = url else {
            return false;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        self.commands
            .notify_info(rust_i18n::t!("profiles.copy_url_toast").into_owned());
        true
    }

    /// Moves the profile at `idx` up (`delta = -1`) or down (`delta = 1`) and dispatches reorder.
    pub fn move_profile(&self, idx: usize, delta: isize, cx: &App) -> bool {
        let ids: Vec<String> = self
            .store
            .read(cx)
            .profiles()
            .profiles
            .iter()
            .map(|p| p.id.clone())
            .collect();
        let Some(next) = reorder_profile_ids(&ids, idx, delta) else {
            return false;
        };
        self.commands.reorder_profiles(next);
        true
    }

    /// Returns the inline remote URL validation error, if any.
    pub fn url_error(&self) -> Option<&str> {
        self.url_error.as_deref()
    }

    /// Returns the one-shot `&flag=clash` retry URL offered after a share-link import failure.
    pub fn share_link_retry_url(&self) -> Option<&str> {
        self.share_link_retry_url.as_deref()
    }

    /// Retries a failed share-link import once with `&flag=clash` appended to the subscription URL.
    pub fn retry_with_clash_flag(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(retry_url) = self.share_link_retry_url.take() else {
            return false;
        };
        self.set_remote_url_input(&retry_url, window, cx);
        self.submit_remote_url(window, cx)
    }

    /// Sets the remote subscription URL input programmatically.
    pub fn set_remote_url_input(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.ensure_url_input(window, cx);
        let value = url.to_owned();
        input.update(cx, |state, cx| {
            state.set_value(value, window, cx);
        });
        self.url_has_text = !url.is_empty();
        self.url_error = None;
        self.share_link_retry_url = None;
        cx.notify();
    }

    /// Validates and submits the current remote subscription URL or `clash://` / `clash-verge://`
    /// deep-link input asynchronously.
    pub fn submit_remote_url(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let input = self.ensure_url_input(window, cx);
        let raw = input.read(cx).value().to_string();
        self.submit_subscription(&raw, true, window, cx)
    }

    fn submit_subscription(
        &mut self,
        raw: &str,
        from_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.importing_url {
            return false;
        }
        let trimmed = raw.trim();
        let parsed_deep_link = parse_deep_link_import_url(trimmed).ok();
        let is_deep_link = parsed_deep_link.is_some();
        if !is_deep_link && !is_valid_subscription_url(trimmed) {
            self.url_error = Some(rust_i18n::t!("profiles.import_bar.invalid_url").into_owned());
            self.share_link_retry_url = None;
            cx.notify();
            return false;
        }

        let retry_target_url = parsed_deep_link
            .as_ref()
            .map(|req| req.url.clone())
            .unwrap_or_else(|| trimmed.to_owned());
        let submitted = trimmed.to_owned();
        self.url_error = None;
        self.share_link_retry_url = None;
        self.importing_url = true;
        self.commands
            .notify_info(rust_i18n::t!("profiles.importing_toast").into_owned());
        cx.notify();

        let bus = self.commands.bus().clone();
        let tokio = self.commands.tokio_handle().clone();
        let commands = self.commands.clone();
        let store = self.store.clone();
        let shell = self.shell.clone();
        let had_active_profile = store.read(cx).profiles().active_profile_id.is_some();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = tokio
                    .spawn(async move {
                        if is_deep_link {
                            bus.import_deep_link(submitted).await
                        } else {
                            bus.import_remote_profile(submitted, None).await
                        }
                    })
                    .await;
                let _ = cx.update(|window, cx| {
                    store.update(cx, |s, cx| s.sync_from_snapshot(cx));
                    let succeeded = matches!(result, Ok(Ok(_)));
                    let is_duplicate = matches!(
                        result,
                        Ok(Err(verve_core::CoreError::DuplicateSubscription { .. }))
                    );
                    let share_link_error = match &result {
                        Ok(Err(err)) if is_share_links_subscription_error(err) => Some((
                            crate::i18n::localize_core_error(err),
                            append_clash_flag_param(&retry_target_url),
                        )),
                        _ => None,
                    };
                    let _ = weak.update(cx, |this, cx| {
                        this.importing_url = false;
                        if succeeded || is_duplicate {
                            if from_input && let Some(url_input) = this.url_input.as_ref() {
                                url_input.update(cx, |state, cx| {
                                    state.set_value("", window, cx);
                                });
                            }
                            if from_input {
                                this.url_has_text = false;
                            }
                            this.url_error = None;
                            this.share_link_retry_url = None;
                        } else if let Some((msg, retry_url)) = share_link_error {
                            this.url_error = Some(msg);
                            this.share_link_retry_url = retry_url;
                        }
                        cx.notify();
                    });
                    match result {
                        Ok(import_result) => {
                            if let Err(ref err) = import_result
                                && !is_duplicate
                            {
                                tracing::warn!(
                                    command = if is_deep_link {
                                        "import_deep_link"
                                    } else {
                                        "import_remote_profile"
                                    },
                                    error_kind = ?std::mem::discriminant(err),
                                    "coordinator command failed"
                                );
                            }
                            let target_id = apply_remote_import_feedback(
                                &commands,
                                &import_result,
                                had_active_profile,
                            );
                            if let Some(profile_id) = target_id {
                                let _ = weak.update(cx, |this, cx| {
                                    this.focus_profile(&profile_id, window, cx);
                                });
                                shell.navigate_to_profile(profile_id, window, cx);
                            }
                        }
                        Err(join_err) => {
                            tracing::error!(
                                command = if is_deep_link {
                                    "import_deep_link"
                                } else {
                                    "import_remote_profile"
                                },
                                is_panic = join_err.is_panic(),
                                error = %join_err,
                                "coordinator command task failed"
                            );
                            commands.notify_core_error(&verve_core::CoreError::ChannelClosed);
                        }
                    }
                });
            })
            .detach();
        true
    }

    /// Reads a subscription URL from the OS clipboard and submits it for import.
    pub fn import_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.url_error = Some(rust_i18n::t!("profiles.import_bar.invalid_url").into_owned());
            cx.notify();
            return false;
        };
        self.set_remote_url_input(text.trim(), window, cx);
        self.submit_remote_url(window, cx)
    }

    /// Opens the scoped [`NewLocalProfileSheet`] in the shell's right-hand side sheet host.
    pub fn open_new_local_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_local_sheet_with_file(None, window, cx);
    }

    /// Opens [`NewLocalProfileSheet`] in [`LocalImportMode::ImportFile`] mode pre-filled with
    /// `path` (and its file stem as the profile name when available).
    pub fn open_import_file_sheet(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_local_sheet_with_file(Some(path), window, cx);
    }

    /// Handles external files dropped onto the Profiles page: opens [`NewLocalProfileSheet`] in
    /// [`LocalImportMode::ImportFile`] mode for the first `.yaml` / `.yml` file, or emits a
    /// localized hint toast when no YAML file is present.
    pub fn handle_external_paths_drop(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(yaml_path) = extract_dropped_yaml_path(paths) {
            self.open_import_file_sheet(&yaml_path, window, cx);
            true
        } else {
            if !paths.is_empty() {
                self.commands
                    .notify_info(rust_i18n::t!("profiles.drop_invalid_file_toast").into_owned());
            }
            false
        }
    }

    fn open_local_sheet_with_file(
        &mut self,
        prefill_path: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let store = self.store.clone();
        let commands = self.commands.clone();
        let shell = self.shell.clone();
        // Establish the return focus before the sheet takes keyboard focus on a new route.
        self.ensure_url_input(window, cx);
        let sheet_title = rust_i18n::t!("profiles.local_sheet.title").into_owned();
        let sheet_view = cx.new(|cx| {
            let mut sheet = NewLocalProfileSheet::new(store, commands, shell, window, cx);
            if let Some(path) = prefill_path {
                sheet.set_mode(LocalImportMode::ImportFile, cx);
                let path_str = path.to_string_lossy().into_owned();
                sheet.set_file_path(&path_str, window, cx);
                if let Some(stem) = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    sheet.set_name(stem, window, cx);
                }
            }
            sheet
        });
        let sheet_weak = sheet_view.downgrade();
        let shell_guard = self.shell.clone();
        self.shell.open_sheet(
            SideSheetSpec::new(sheet_title, sheet_view.into())
                .width(px(LOCAL_SHEET_WIDTH_PX))
                .before_close(move |window, cx| {
                    let (busy, dirty) = sheet_weak
                        .read_with(cx, |sheet, cx| (sheet.is_importing(), sheet.is_dirty(cx)))
                        .unwrap_or_default();
                    if busy {
                        return false;
                    }
                    if !dirty {
                        return true;
                    }
                    shell_guard.confirm_discard_unsaved_sheet(window, cx);
                    false
                }),
            window,
            cx,
        );
    }

    /// Refreshes all registered remote profiles asynchronously and emits a summary toast.
    pub fn refresh_all_remote_profiles(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.refreshing_all {
            return false;
        }
        let has_remote = self
            .store
            .read(cx)
            .profiles()
            .profiles
            .iter()
            .any(|p| matches!(p.source, ProfileSource::Remote { .. }));
        if !has_remote {
            return false;
        }

        self.refreshing_all = true;
        cx.notify();

        let commands = self.commands.clone();
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = commands.request_refresh_all_profiles().await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.refreshing_all = false;
                        cx.notify();
                    });
                    match result {
                        Ok(batch) => {
                            if batch.failed.is_empty() {
                                commands.notify_info(
                                    rust_i18n::t!(
                                        "profiles.update_all_success_toast",
                                        updated = batch.updated.len()
                                    )
                                    .into_owned(),
                                );
                            } else {
                                commands.notify_error(
                                    rust_i18n::t!(
                                        "profiles.update_all_partial_toast",
                                        updated = batch.updated.len(),
                                        failed = batch.failed.len()
                                    )
                                    .into_owned(),
                                );
                            }
                        }
                        Err(err) => {
                            commands.notify_core_error(&err);
                        }
                    }
                });
            })
            .detach();
        true
    }

    /// Opens the global [`OverrideWorkbenchSheet`] (`720px` wide) in the shell's side sheet host.
    pub fn open_global_overrides_sheet(
        &mut self,
        initial_tab: OverrideWorkbenchTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let store = self.store.clone();
        let commands = self.commands.clone();
        let title = rust_i18n::t!("profiles.workbench.global_title").into_owned();
        let shell_for_sheet = self.shell.clone();
        let view = cx.new(|cx| {
            OverrideWorkbenchSheet::global(initial_tab, store, commands, window, cx)
                .with_shell(shell_for_sheet)
        });
        let sheet_weak = view.downgrade();
        let shell_guard = self.shell.clone();
        self.shell.open_sheet(
            SideSheetSpec::new(title, view.into())
                .width(px(WORKBENCH_SHEET_WIDTH_PX))
                .before_close(move |window, cx| {
                    let dirty = sheet_weak
                        .read_with(cx, |sheet, cx| sheet.is_dirty(cx))
                        .unwrap_or(false);
                    if !dirty {
                        return true;
                    }
                    shell_guard.confirm_discard_unsaved_sheet(window, cx);
                    false
                }),
            window,
            cx,
        );
    }

    /// Opens the [`OverrideWorkbenchSheet`] (`720px` wide) scoped to `profile_id`.
    pub fn open_profile_workbench(
        &mut self,
        profile_id: &str,
        initial_tab: OverrideWorkbenchTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(entry) = self
            .store
            .read(cx)
            .profiles()
            .profiles
            .iter()
            .find(|p| p.id == profile_id)
            .cloned()
        else {
            return false;
        };
        let store = self.store.clone();
        let commands = self.commands.clone();
        let title =
            rust_i18n::t!("profiles.workbench.profile_title", name = entry.name).into_owned();
        let shell_for_sheet = self.shell.clone();
        let view = cx.new(|cx| {
            OverrideWorkbenchSheet::for_profile(
                entry.id,
                entry.name,
                initial_tab,
                store,
                commands,
                window,
                cx,
            )
            .with_shell(shell_for_sheet)
        });
        let sheet_weak = view.downgrade();
        let shell_guard = self.shell.clone();
        self.shell.open_sheet(
            SideSheetSpec::new(title, view.into())
                .width(px(WORKBENCH_SHEET_WIDTH_PX))
                .before_close(move |window, cx| {
                    let dirty = sheet_weak
                        .read_with(cx, |sheet, cx| sheet.is_dirty(cx))
                        .unwrap_or(false);
                    if !dirty {
                        return true;
                    }
                    shell_guard.confirm_discard_unsaved_sheet(window, cx);
                    false
                }),
            window,
            cx,
        );
        true
    }

    /// Opens the [`ProfileMetaSheet`] (`440px` wide) to edit metadata for `profile_id`.
    pub fn open_profile_meta(
        &mut self,
        profile_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(entry) = self
            .store
            .read(cx)
            .profiles()
            .profiles
            .iter()
            .find(|p| p.id == profile_id)
            .cloned()
        else {
            return false;
        };
        let commands = self.commands.clone();
        let shell = self.shell.clone();
        let title = rust_i18n::t!("profiles.meta_sheet.title", name = entry.name).into_owned();
        let view = cx.new(|cx| ProfileMetaSheet::new(entry, commands, shell, window, cx));
        let sheet_weak = view.downgrade();
        let shell_guard = self.shell.clone();
        self.shell.open_sheet(
            SideSheetSpec::new(title, view.into())
                .width(px(META_SHEET_WIDTH_PX))
                .before_close(move |window, cx| {
                    let dirty = sheet_weak
                        .read_with(cx, |sheet, cx| sheet.is_dirty(cx))
                        .unwrap_or(false);
                    if !dirty {
                        return true;
                    }
                    shell_guard.confirm_discard_unsaved_sheet(window, cx);
                    false
                }),
            window,
            cx,
        );
        true
    }

    /// Resolves `profile_id`'s raw YAML file path and launches it in the host OS default editor.
    pub fn open_profile_externally(
        &mut self,
        profile_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let exists = self
            .store
            .read(cx)
            .profiles()
            .profiles
            .iter()
            .any(|p| p.id == profile_id);
        if !exists {
            return false;
        }
        let commands = self.commands.clone();
        let target = OverrideTarget::ProfileRaw(profile_id.to_owned());
        window
            .spawn(cx, async move |_| {
                match commands.resolve_override_file_path(target).await {
                    Ok(path) => {
                        if let Err(err) = open_file_in_os_editor(&path) {
                            commands.notify_error(
                                rust_i18n::t!(
                                    "profiles.open_external_error",
                                    error = err.to_string()
                                )
                                .into_owned(),
                            );
                        }
                    }
                    Err(err) => {
                        commands.notify_core_error(&err);
                    }
                }
            })
            .detach();
        true
    }

    /// Opens the scoped detail side sheet for the profile with `profile_id`.
    pub fn open_profile_detail(
        &mut self,
        profile_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let profiles = self.store.read(cx).profiles().clone();
        let Some(entry) = profiles
            .profiles
            .iter()
            .find(|p| p.id == profile_id)
            .cloned()
        else {
            return false;
        };
        let store = self.store.clone();
        let commands = self.commands.clone();
        let sheet_title = rust_i18n::t!("profiles.sheet.title", name = entry.name).into_owned();
        let detail_view =
            cx.new(|cx| ProfileDetailSheet::new(entry, store, commands, self.shell.clone(), cx));
        self.shell.open_sheet(
            SideSheetSpec::new(sheet_title, detail_view.into()).width(px(DETAIL_SHEET_WIDTH_PX)),
            window,
            cx,
        );
        true
    }

    /// Opens a destructive confirmation dialog to delete the profile with `profile_id`.
    pub fn open_delete_confirm(
        &mut self,
        profile_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let profiles = self.store.read(cx).profiles().clone();
        let Some(entry) = profiles
            .profiles
            .iter()
            .find(|p| p.id == profile_id)
            .cloned()
        else {
            return false;
        };

        let delete_cmd = self.commands.clone();
        let delete_id = entry.id.clone();
        let title = rust_i18n::t!("profiles.delete_confirm.title", name = entry.name).into_owned();
        let description = rust_i18n::t!("profiles.delete_confirm.desc").into_owned();
        let confirm_label = rust_i18n::t!("common.delete").into_owned();

        self.shell.open_confirm(
            ConfirmDialogSpec::new(title, description, confirm_label, move |_, _| {
                delete_cmd.delete_profile(delete_id.clone());
            })
            .destructive(true),
            window,
            cx,
        );
        true
    }

    pub(crate) fn focus_subscription_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.ensure_url_input(window, cx);
        let focus = input.read(cx).presentation().focus_handle().clone();
        if !focus.is_focused(window) {
            self.return_focus = window.focused(cx);
            focus.focus(window, cx);
        }
        self.scroll.set_offset(gpui::Point::default());
        cx.notify();
    }

    fn ensure_url_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextFieldState> {
        let desired_placeholder = rust_i18n::t!("profiles.import_bar.placeholder").into_owned();
        if let Some(existing) = self.url_input.as_ref() {
            if existing.read(cx).presentation().placeholder().as_ref()
                != desired_placeholder.as_str()
            {
                existing.update(cx, |state, cx| {
                    state.set_placeholder(desired_placeholder, window, cx);
                });
            }
            return existing.clone();
        }

        let input = cx.new(|cx| TextFieldState::new(window, cx).placeholder(desired_placeholder));
        if self.store.read(cx).profiles().profiles.is_empty() {
            self.return_focus = window.focused(cx);
            input
                .read(cx)
                .presentation()
                .focus_handle()
                .focus(window, cx);
        }
        let sub = cx.subscribe_in(
            &input,
            window,
            |this, input, event: &TextFieldEvent, window, cx| match event {
                TextFieldEvent::Change => {
                    let has_text = !input.read(cx).value().is_empty();
                    let visibility_changed = this.url_has_text != has_text;
                    this.url_has_text = has_text;
                    let cleared_err = this.url_error.take().is_some();
                    let cleared_retry = this.share_link_retry_url.take().is_some();
                    if visibility_changed || cleared_err || cleared_retry {
                        cx.notify();
                    }
                }
                TextFieldEvent::PressEnter { .. } => {
                    this.submit_remote_url(window, cx);
                }
                _ => {}
            },
        );
        self.url_input = Some(input.clone());
        self._url_input_sub = Some(sub);
        input
    }
}

impl Render for ProfilesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let url_input = self.ensure_url_input(window, cx);
        let (profiles, settings) = {
            let store = self.store.read(cx);
            (store.profiles().clone(), store.settings().clone())
        };
        let now_unix = current_unix_secs();

        let has_remote_profiles = profiles
            .profiles
            .iter()
            .any(|p| matches!(p.source, ProfileSource::Remote { .. }));

        let url_focused = url_input
            .read(cx)
            .presentation()
            .focus_handle()
            .is_focused(window);
        let has_url_error = self.url_error.is_some();

        let paste_label = rust_i18n::t!("profiles.import_bar.paste_btn").into_owned();
        let weak_paste = cx.weak_entity();
        let paste_btn = Tooltip::plain(
            "profiles-clipboard-tooltip",
            IconButton::new(
                "profiles-clipboard-import-btn",
                paste_label.clone(),
                symbol_icon(Symbol::CONTENT_PASTE),
            )
            .size(ControlSize::Small)
            .disabled(self.importing_url)
            .on_activate(move |window, cx| {
                let _ = weak_paste.update(cx, |this, cx| {
                    this.import_from_clipboard(window, cx);
                });
            }),
            paste_label,
        );

        let weak_import = cx.weak_entity();
        let import_btn = Button::new(
            "profiles-url-import-btn",
            rust_i18n::t!("common.import").into_owned(),
        )
        .size(ControlSize::Small)
        .variant(ButtonVariant::Filled)
        .leading_icon(symbol_icon(Symbol::DOWNLOAD))
        .loading(self.importing_url)
        .on_activate(move |window, cx| {
            let _ = weak_import.update(cx, |this, cx| {
                this.submit_remote_url(window, cx);
            });
        });

        let link_icon_color = if has_url_error {
            tokens.error
        } else if url_focused {
            tokens.primary
        } else {
            tokens.on_surface_variant
        };

        let importing_url = self.importing_url;
        let pill_bar = div()
            .when(profiles.profiles.is_empty() && !importing_url, |bar| {
                let shell = self.shell.clone();
                let input = url_input.clone();
                let return_focus = self.return_focus.clone();
                bar.on_key_down(move |event, window, cx| {
                    let field = input.read(cx);
                    if event.keystroke.key == "escape"
                        && field.value().is_empty()
                        && field.presentation().focus_handle().is_focused(window)
                    {
                        cx.stop_propagation();
                        if let Some(handle) = &return_focus {
                            handle.focus(window, cx);
                        }
                        shell.navigate(RouteId::Overview, window, cx);
                    }
                })
            })
            .w_full()
            .rounded_full()
            .when(has_url_error, |el| el.border_2().border_color(tokens.error))
            .child(
                SearchBar::inline(
                    "profiles-url-input",
                    rust_i18n::t!("profiles.import_bar.url_label").into_owned(),
                    &url_input,
                )
                .clear_button(!importing_url)
                .style(SearchStyle {
                    container: Some(if url_focused {
                        tokens.surface_container_highest
                    } else {
                        tokens.surface_container_high
                    }),
                    input_colors: Some(TextFieldColors {
                        focused: TextFieldColorOverrides {
                            indicator: Some(if has_url_error {
                                tokens.error
                            } else {
                                tokens.primary
                            }),
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .leading(
                    div()
                        .text_color(link_icon_color)
                        .child(symbol_icon(Symbol::LINK).size(px(20.0))),
                )
                .input(move |field| field.invalid(has_url_error).disabled(importing_url))
                .trailing(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(self.substore_button(cx))
                        .child(self.qr_picker(cx))
                        .child(paste_btn)
                        .child(DockDivider::new())
                        .child(import_btn),
                ),
            );

        let mut import_section = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(pill_bar);
        if self.url_error.is_some() || self.share_link_retry_url.is_some() {
            let mut err_row = div()
                .px(px(18.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0));
            if let Some(err) = self.url_error.as_ref() {
                err_row = err_row.child(
                    div().flex_1().min_w_0().child(
                        Text::label_medium(err.clone())
                            .emphasized(true)
                            .wrap()
                            .color(ColorRole::Error),
                    ),
                );
            }
            if self.share_link_retry_url.is_some() {
                let weak_retry = cx.weak_entity();
                err_row = err_row.child(
                    Button::new(
                        "profiles-retry-clash-flag-btn",
                        rust_i18n::t!("profiles.import_bar.retry_clash_flag_btn").into_owned(),
                    )
                    .size(ControlSize::ExtraSmall)
                    .variant(ButtonVariant::FilledTonal)
                    .leading_icon(symbol_icon(Symbol::REFRESH))
                    .disabled(self.importing_url)
                    .on_activate(move |window, cx| {
                        let _ = weak_retry.update(cx, |this, cx| {
                            this.retry_with_clash_flag(window, cx);
                        });
                    }),
                );
            }
            import_section = import_section.child(err_row);
        }

        let mut canvas = PageCanvas::new().gap(px(16.0));

        if let Some(diag) = profiles.last_compile_diagnostic.as_ref() {
            canvas = canvas.child(
                Banner::new("profiles-compile-diagnostic", diag.to_string())
                    .title(rust_i18n::t!("profiles.compile_failed").into_owned())
                    .tone(SemanticTone::Danger)
                    .shape(CornerShape::Radii([20.0; 4]))
                    .colors(BannerColors {
                        container: Some(tokens.error_container),
                        title: Some(tokens.on_error_container),
                        message: Some(tokens.on_error_container),
                        icon: Some(tokens.error),
                        border: Some(gpui::transparent_black()),
                        dismiss: Some(tokens.on_error_container),
                    })
                    .icon(symbol_icon_filled(Symbol::ERROR)),
            );
        }

        if !profiles.last_compile_skipped.is_empty() {
            let details = profiles
                .last_compile_skipped
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            canvas = canvas.child(
                Banner::new("profiles-overrides-skipped", details)
                    .title(
                        rust_i18n::t!(
                            "profiles.overrides_skipped",
                            count = profiles.last_compile_skipped.len()
                        )
                        .into_owned(),
                    )
                    .tone(SemanticTone::Warning)
                    .shape(CornerShape::Radii([20.0; 4]))
                    .colors(BannerColors {
                        container: Some(tokens.warning_container),
                        title: Some(tokens.on_warning_container),
                        message: Some(tokens.on_warning_container),
                        icon: Some(tokens.warning),
                        border: Some(gpui::transparent_black()),
                        dismiss: Some(tokens.on_warning_container),
                    })
                    .icon(symbol_icon_filled(Symbol::WARNING)),
            );
        }

        canvas = canvas.child(import_section);

        if profiles.profiles.is_empty() {
            let weak_empty = cx.weak_entity();
            canvas = canvas.child(
                EmptyCanvas::new(rust_i18n::t!("profiles.empty.title").into_owned())
                    .inline(window.viewport_size().height < px(600.0))
                    .icon(symbol_icon(Symbol::DESCRIPTION).size(px(32.0)))
                    .action(
                        Button::new(
                            "profiles-empty-new-local",
                            rust_i18n::t!("profiles.new_local_btn").into_owned(),
                        )
                        .size(ControlSize::Small)
                        .variant(ButtonVariant::Filled)
                        .leading_icon(symbol_icon(Symbol::ADD))
                        .on_activate(move |window, cx| {
                            let _ = weak_empty.update(cx, |this, cx| {
                                this.open_new_local_sheet(window, cx);
                            });
                        }),
                    ),
            );
        } else {
            let rows = profiles.profiles.iter().enumerate().map(|(idx, entry)| {
                self.render_profile_row(idx, entry, &profiles, &settings, now_unix, &tokens, cx)
            });
            canvas = canvas.child(SegmentedGroup::new().rows(rows));
        }

        let is_empty = profiles.profiles.is_empty();
        let weak_global_overrides = cx.weak_entity();
        let mut floating_dock = FloatingActionDock::new(
            "profiles-floating-dock",
            rust_i18n::t!("profiles.title").into_owned(),
        )
        .track_scroll(&self.scroll)
        .scroll_state(&self.dock_scroll_state)
        .scroll_behavior(ToolbarScrollBehavior {
            exit_direction: Some(ToolbarExitDirection::Bottom),
            ..Default::default()
        });
        if !is_empty {
            let weak_new = cx.weak_entity();
            floating_dock = floating_dock.child(
                Button::new(
                    "profiles-new-local-btn",
                    rust_i18n::t!("profiles.new_local_btn").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::Text)
                .leading_icon(symbol_icon(Symbol::ADD))
                .on_activate(move |window, cx| {
                    let _ = weak_new.update(cx, |this, cx| {
                        this.open_new_local_sheet(window, cx);
                    });
                }),
            );
        }
        floating_dock = floating_dock.child(
            Button::new(
                "profiles-global-overrides-btn",
                rust_i18n::t!("profiles.global_overrides_btn").into_owned(),
            )
            .size(ControlSize::Small)
            .variant(ButtonVariant::Text)
            .leading_icon(symbol_icon(Symbol::TUNE))
            .on_activate(move |window, cx| {
                let _ = weak_global_overrides.update(cx, |this, cx| {
                    this.open_global_overrides_sheet(OverrideWorkbenchTab::GlobalMerge, window, cx);
                });
            }),
        );
        if !is_empty {
            let binding = cx.weak_entity();
            let label = rust_i18n::t!("profiles.binding.title").into_owned();
            floating_dock = floating_dock.child(Tooltip::plain(
                "network-binding-tip",
                IconButton::new(
                    "profiles-network-binding",
                    label.clone(),
                    symbol_icon(Symbol::LAN),
                )
                .size(ControlSize::Small)
                .on_activate(move |window, cx| {
                    let _ = binding.update(cx, |this, cx| this.open_network_binding(window, cx));
                }),
                label,
            ));
            let weak_update_all = cx.weak_entity();
            floating_dock = floating_dock.child(DockDivider::new()).child(
                Button::new(
                    "profiles-update-all-btn",
                    rust_i18n::t!("profiles.update_all_btn").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::Filled)
                .leading_icon(symbol_icon(Symbol::SYNC))
                .loading(self.refreshing_all)
                .disabled(!has_remote_profiles)
                .on_activate(move |window, cx| {
                    let _ = weak_update_all.update(cx, |this, cx| {
                        this.refresh_all_remote_profiles(window, cx);
                    });
                }),
            );
        }

        div()
            .id("profiles-page")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.handle_external_paths_drop(paths.paths(), window, cx);
            }))
            .child(
                div()
                    .id("profiles-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(canvas),
            )
            .child(Scrollbar::vertical("profiles-scrollbar", &self.scroll))
            .child(floating_dock)
    }
}

#[cfg(test)]
mod tests {
    use verve_core::validate_profile_yaml;

    use super::*;

    fn sample_usage(upload: u64, download: u64, total: Option<u64>) -> ProfileUsage {
        ProfileUsage {
            profile_id: "sub-1".into(),
            upload_bytes: upload,
            download_bytes: download,
            total_bytes: total,
            expire_unix_secs: None,
            updated_at_unix_secs: 1_750_000_000,
        }
    }

    #[test]
    fn quota_fraction_handles_zero_partial_full_and_overflow() {
        assert_eq!(compute_quota_fraction(&sample_usage(100, 200, None)), None);
        assert_eq!(
            compute_quota_fraction(&sample_usage(100, 200, Some(0))),
            None
        );
        assert_eq!(
            compute_quota_fraction(&sample_usage(0, 0, Some(1_000))),
            Some(0.0)
        );
        let half = compute_quota_fraction(&sample_usage(250, 250, Some(1_000))).unwrap();
        assert!((half - 0.5).abs() < 1e-6);
        assert_eq!(
            compute_quota_fraction(&sample_usage(u64::MAX, 100, Some(1_000))),
            Some(1.0)
        );
    }

    #[test]
    fn expiration_status_treats_zero_and_negative_as_never() {
        let now = 1_800_000_000_i64;
        assert_eq!(classify_expiration(None, now), ExpirationStatus::Never);
        assert_eq!(classify_expiration(Some(0), now), ExpirationStatus::Never);
        assert_eq!(classify_expiration(Some(-42), now), ExpirationStatus::Never);
        assert_eq!(
            classify_expiration(Some(now - 1), now),
            ExpirationStatus::Expired
        );
        assert_eq!(
            classify_expiration(Some(now), now),
            ExpirationStatus::ExpiringSoon
        );
        assert_eq!(
            classify_expiration(Some(now + EXPIRING_SOON_WINDOW_SECS), now),
            ExpirationStatus::ExpiringSoon
        );
        assert_eq!(
            classify_expiration(Some(now + EXPIRING_SOON_WINDOW_SECS + 1), now),
            ExpirationStatus::Valid
        );
    }

    #[test]
    fn redact_subscription_host_strips_tokens_paths_and_userinfo() {
        assert_eq!(
            redact_subscription_host(
                "https://3j28z.no-mad-sub.one/api/v1/client/subscribe?token=SUPERSECRET"
            ),
            "3j28z.no-mad-sub.one"
        );
        assert_eq!(
            redact_subscription_host("https://user:pass@sub.example.com:8443/clash.yaml?k=v"),
            "sub.example.com:8443"
        );
        assert_eq!(
            redact_subscription_host("http://127.0.0.1:8080/sub"),
            "127.0.0.1:8080"
        );
        assert_eq!(redact_subscription_host(""), "***");
    }

    #[test]
    fn redact_subscription_url_strips_tokens_and_userinfo() {
        assert_eq!(
            redact_subscription_url(
                "https://3j28z.no-mad-sub.one/api/v1/client/subscribe?token=SUPERSECRET"
            ),
            "https://3j28z.no-mad-sub.one/api/v1/client/subscribe?***"
        );
        assert_eq!(
            redact_subscription_url("https://user:pass@sub.example.com:8443/clash.yaml?k=v#frag"),
            "https://sub.example.com:8443/clash.yaml?***"
        );
        assert_eq!(
            redact_subscription_url("http://127.0.0.1:8080/sub"),
            "http://127.0.0.1:8080/sub"
        );
        assert_eq!(redact_subscription_url(""), "***");
    }

    #[test]
    fn subscription_url_validation_accepts_http_https_only() {
        assert!(is_valid_subscription_url(
            "https://sub.example.com/clash.yaml"
        ));
        assert!(is_valid_subscription_url("  http://127.0.0.1:8080/sub  "));
        assert!(!is_valid_subscription_url("ftp://example.com/sub.yaml"));
        assert!(!is_valid_subscription_url("https://example.com/has space"));
    }

    #[test]
    fn default_local_yaml_template_is_valid() {
        assert!(validate_profile_yaml(DEFAULT_LOCAL_YAML_TEMPLATE).is_ok());
    }

    #[test]
    fn format_update_interval_formats_minutes_and_hours() {
        assert_eq!(format_update_interval(15), "15m");
        assert_eq!(format_update_interval(60), "60m");
        assert_eq!(format_update_interval(120), "2h");
        assert_eq!(format_update_interval(1440), "24h");
    }
}
