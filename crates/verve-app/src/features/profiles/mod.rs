//! Profiles feature slice: remote subscription import, local YAML creation/file import,
//! profile registry cards with quota, expiry & override badges, activation, batch refresh,
//! deletion, native `verve-editor` override workbench, and profile metadata editor sheets.

pub mod editor_sheet;
pub mod import_sheet;
pub mod meta_sheet;

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    App, AppContext, ClipboardItem, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, ScrollHandle, StatefulInteractiveElement, Styled, Subscription, Window,
    div, prelude::FluentBuilder, px,
};
use gpui_material::{
    Banner, Button, ButtonVariant, IconButton, LinearProgress, SemanticTone, TextField,
    TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::config::{ProfileEntry, ProfileSource, ProfileUsage};
use verve_core::{DomainKind, OverrideTarget, ProfilesSlice};
use verve_ui_kit::{
    EmptyState, HealthIndicator, KernelHealthState, MetricTile, SectionCard, format_bytes,
    format_unix_date, format_unix_datetime, theme_tokens,
};

pub use editor_sheet::{
    OverrideWorkbenchScope, OverrideWorkbenchSheet, OverrideWorkbenchTab,
    STARTER_JS_SCRIPT_TEMPLATE, STARTER_MERGE_YAML_TEMPLATE, WorkbenchPanelTab,
    map_compile_diagnostics, open_file_in_os_editor,
};
pub use import_sheet::{DEFAULT_LOCAL_YAML_TEMPLATE, LocalImportMode, NewLocalProfileSheet};
pub use meta_sheet::{
    MAX_SUBSCRIPTION_TIMEOUT_SECS, MIN_SUBSCRIPTION_TIMEOUT_SECS, ParsedProfileMeta,
    ProfileMetaFormError, ProfileMetaSheet, parse_profile_meta_form,
};

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::symbol_icon;
use crate::shell::sheet_host::{ConfirmDialogSpec, ShellHandle, SideSheetSpec};

const EXPIRING_SOON_WINDOW_SECS: i64 = 7 * 86_400;
const LOCAL_SHEET_WIDTH_PX: f32 = 440.0;
const META_SHEET_WIDTH_PX: f32 = 440.0;
const DETAIL_SHEET_WIDTH_PX: f32 = 420.0;
const WORKBENCH_SHEET_WIDTH_PX: f32 = 720.0;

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
    /// Subscription does not specify an expiration timestamp (`expire_unix_secs == None`).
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

/// Computes the clamped traffic quota usage fraction in `0.0..=1.0`.
///
/// Returns `None` when `usage.total_bytes` is `None` or `Some(0)` (unlimited/unspecified quota).
pub fn compute_quota_fraction(usage: &ProfileUsage) -> Option<f32> {
    let total = usage.total_bytes.filter(|&bytes| bytes > 0)?;
    let used = usage.upload_bytes.saturating_add(usage.download_bytes);
    let ratio = (used as f64 / total as f64).clamp(0.0, 1.0);
    Some(ratio as f32)
}

/// Classifies an optional subscription expiration timestamp against `now_unix_secs`.
pub const fn classify_expiration(
    expire_unix_secs: Option<i64>,
    now_unix_secs: i64,
) -> ExpirationStatus {
    match expire_unix_secs {
        None => ExpirationStatus::Never,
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

fn quota_tone(fraction: f32) -> SemanticTone {
    if fraction >= 0.95 {
        SemanticTone::Danger
    } else if fraction >= 0.80 {
        SemanticTone::Warning
    } else {
        SemanticTone::Default
    }
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Vertical feature view managing remote subscriptions, local YAML profiles, activation,
/// traffic quotas, expiration metadata, and scoped inspection/import drawers.
pub struct ProfilesView {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    scroll: ScrollHandle,
    url_input: Option<Entity<TextFieldState>>,
    url_error: Option<String>,
    refreshing_all: bool,
    pending_refresh_ids: HashSet<String>,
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
        Self {
            store,
            commands,
            shell,
            scroll: ScrollHandle::new(),
            url_input: None,
            url_error: None,
            refreshing_all: false,
            pending_refresh_ids: HashSet::new(),
            _url_input_sub: None,
            _store_sub: store_sub,
        }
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

    fn is_profile_refreshing_in_slice(&self, profile_id: &str, profiles: &ProfilesSlice) -> bool {
        self.pending_refresh_ids.contains(profile_id)
            || profiles.refreshing_profile_ids.contains(profile_id)
    }

    /// Refreshes remote profile `profile_id` asynchronously, suppressing duplicate triggers
    /// while a refresh for that profile is already in flight.
    ///
    /// Returns `false` if the profile is already refreshing.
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
        commands.notify_info(
            rust_i18n::t!("profiles.refreshing_toast", name = profile_name.into()).into_owned(),
        );
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = commands.request_refresh_profile(profile_id.clone()).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.pending_refresh_ids.remove(&profile_id);
                        cx.notify();
                    });
                    if let Err(err) = result {
                        commands.notify_error(err.to_string());
                    }
                });
            })
            .detach();
        true
    }

    /// Copies the remote subscription URL of `profile_id` to the system clipboard and emits a toast.
    ///
    /// Returns `false` if `profile_id` is not found or is a local profile.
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
    ///
    /// Returns `false` when the move is out of bounds.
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

    /// Sets the remote subscription URL input programmatically.
    pub fn set_remote_url_input(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.ensure_url_input(window, cx);
        let value = url.to_owned();
        input.update(cx, |state, cx| {
            state.set_value(value, window, cx);
        });
        self.url_error = None;
        cx.notify();
    }

    /// Validates and submits the current remote subscription URL input.
    ///
    /// Returns `true` when validation succeeded and `import_remote_profile` was dispatched.
    pub fn submit_remote_url(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let input = self.ensure_url_input(window, cx);
        let raw = input.read(cx).value().to_string();
        let trimmed = raw.trim();
        if !is_valid_subscription_url(trimmed) {
            self.url_error = Some(rust_i18n::t!("profiles.import_bar.invalid_url").into_owned());
            cx.notify();
            return false;
        }

        self.url_error = None;
        self.commands
            .import_remote_profile(trimmed.to_owned(), None);
        self.commands
            .notify_info(rust_i18n::t!("profiles.importing_toast").into_owned());
        input.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        cx.notify();
        true
    }

    /// Opens the scoped [`NewLocalProfileSheet`] in the shell's right-hand side sheet host.
    pub fn open_new_local_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let commands = self.commands.clone();
        let shell = self.shell.clone();
        let sheet_title = rust_i18n::t!("profiles.local_sheet.title").into_owned();
        let sheet_view = cx.new(|cx| NewLocalProfileSheet::new(store, commands, shell, window, cx));
        self.shell.open_sheet(
            SideSheetSpec::new(sheet_title, sheet_view.into()).width(px(LOCAL_SHEET_WIDTH_PX)),
            window,
            cx,
        );
    }

    /// Refreshes all registered remote profiles asynchronously and emits a summary toast.
    ///
    /// Returns `false` if no remote profiles exist or a batch refresh is already running.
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
                            commands.notify_error(err.to_string());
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
        let view =
            cx.new(|cx| OverrideWorkbenchSheet::global(initial_tab, store, commands, window, cx));
        self.shell.open_sheet(
            SideSheetSpec::new(title, view.into()).width(px(WORKBENCH_SHEET_WIDTH_PX)),
            window,
            cx,
        );
    }

    /// Opens the [`OverrideWorkbenchSheet`] (`720px` wide) scoped to `profile_id`.
    ///
    /// Returns `false` if no registered profile matches `profile_id`.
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
        });
        self.shell.open_sheet(
            SideSheetSpec::new(title, view.into()).width(px(WORKBENCH_SHEET_WIDTH_PX)),
            window,
            cx,
        );
        true
    }

    /// Opens the [`ProfileMetaSheet`] (`440px` wide) to edit metadata for `profile_id`.
    ///
    /// Returns `false` if no registered profile matches `profile_id`.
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
        self.shell.open_sheet(
            SideSheetSpec::new(title, view.into()).width(px(META_SHEET_WIDTH_PX)),
            window,
            cx,
        );
        true
    }

    /// Resolves `profile_id`'s raw YAML file path and launches it in the host OS default editor.
    ///
    /// Returns `false` if no registered profile matches `profile_id`.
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
                        commands.notify_error(err.to_string());
                    }
                }
            })
            .detach();
        true
    }

    /// Opens the scoped detail side sheet for the profile with `profile_id`.
    ///
    /// Returns `false` if no registered profile matches `profile_id`.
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
        let usage = profiles.usages.get(&entry.id).cloned();
        let is_active = profiles.active_profile_id.as_deref() == Some(entry.id.as_str());
        let sheet_title = rust_i18n::t!("profiles.sheet.title", name = entry.name).into_owned();
        let detail_view = cx.new(|_| ProfileDetailSheet {
            entry,
            usage,
            active: is_active,
            scroll: ScrollHandle::new(),
        });
        self.shell.open_sheet(
            SideSheetSpec::new(sheet_title, detail_view.into()).width(px(DETAIL_SHEET_WIDTH_PX)),
            window,
            cx,
        );
        true
    }

    /// Opens a destructive confirmation dialog to delete the profile with `profile_id`.
    ///
    /// Returns `false` if no registered profile matches `profile_id`.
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

    fn ensure_url_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextFieldState> {
        if let Some(existing) = self.url_input.as_ref() {
            return existing.clone();
        }

        let input = cx.new(|cx| TextFieldState::new(window, cx).placeholder("https://..."));
        let sub = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &TextFieldEvent, window, cx| match event {
                TextFieldEvent::Change => {
                    if this.url_error.take().is_some() {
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
        let store = self.store.read(cx);
        let profiles = store.profiles().clone();
        let now_unix = current_unix_secs();

        let has_remote_profiles = profiles
            .profiles
            .iter()
            .any(|p| matches!(p.source, ProfileSource::Remote { .. }));

        let weak_update_all = cx.weak_entity();
        let weak_global_overrides = cx.weak_entity();
        let weak_new = cx.weak_entity();
        let page_header = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tokens.on_surface)
                    .child(rust_i18n::t!("profiles.title").into_owned()),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Button::new(
                            "profiles-update-all-btn",
                            rust_i18n::t!("profiles.update_all_btn").into_owned(),
                        )
                        .variant(ButtonVariant::Outlined)
                        .leading_icon(symbol_icon(Symbol::SYNC))
                        .disabled(!has_remote_profiles)
                        .loading(self.refreshing_all)
                        .on_activate(move |window, cx| {
                            let _ = weak_update_all.update(cx, |this, cx| {
                                this.refresh_all_remote_profiles(window, cx);
                            });
                        }),
                    )
                    .child(
                        Button::new(
                            "profiles-global-overrides-btn",
                            rust_i18n::t!("profiles.global_overrides_btn").into_owned(),
                        )
                        .variant(ButtonVariant::Outlined)
                        .leading_icon(symbol_icon(Symbol::TUNE))
                        .on_activate(move |window, cx| {
                            let _ = weak_global_overrides.update(cx, |this, cx| {
                                this.open_global_overrides_sheet(
                                    OverrideWorkbenchTab::GlobalMerge,
                                    window,
                                    cx,
                                );
                            });
                        }),
                    )
                    .child(
                        Button::new(
                            "profiles-new-local-btn",
                            rust_i18n::t!("profiles.new_local_btn").into_owned(),
                        )
                        .variant(ButtonVariant::FilledTonal)
                        .leading_icon(symbol_icon(Symbol::ADD))
                        .on_activate(move |window, cx| {
                            let _ = weak_new.update(cx, |this, cx| {
                                this.open_new_local_sheet(window, cx);
                            });
                        }),
                    ),
            );

        let mut url_field = TextField::outlined(
            "profiles-url-input",
            rust_i18n::t!("profiles.import_bar.url_label").into_owned(),
            &url_input,
        )
        .show_label(false)
        .clearable(true)
        .min_height(px(40.0));

        if let Some(err) = self.url_error.as_ref() {
            url_field = url_field.error(err.clone());
        }

        let weak_import = cx.weak_entity();
        let import_bar = SectionCard::new()
            .title(rust_i18n::t!("profiles.import_bar.title").into_owned())
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(12.0))
                    .child(div().flex_1().min_w_0().child(url_field))
                    .child(
                        div().flex_none().child(
                            Button::new(
                                "profiles-url-import-btn",
                                rust_i18n::t!("common.import").into_owned(),
                            )
                            .variant(ButtonVariant::Filled)
                            .leading_icon(symbol_icon(Symbol::DOWNLOAD))
                            .on_activate(move |window, cx| {
                                let _ = weak_import.update(cx, |this, cx| {
                                    this.submit_remote_url(window, cx);
                                });
                            }),
                        ),
                    ),
            );

        let mut root = div()
            .id("profiles-page")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(20.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(page_header)
            .child(import_bar);

        if let Some(diag) = profiles.last_compile_diagnostic.as_ref() {
            root = root.child(
                Banner::new("profiles-compile-diagnostic", diag.to_string())
                    .title(rust_i18n::t!("profiles.compile_failed").into_owned())
                    .tone(SemanticTone::Danger),
            );
        }

        if profiles.profiles.is_empty() {
            let weak_empty = cx.weak_entity();
            return root.child(
                EmptyState::new(rust_i18n::t!("profiles.empty.title").into_owned(), "").action(
                    Button::new(
                        "profiles-empty-new-local",
                        rust_i18n::t!("profiles.new_local_btn").into_owned(),
                    )
                    .variant(ButtonVariant::FilledTonal)
                    .leading_icon(symbol_icon(Symbol::ADD))
                    .on_activate(move |window, cx| {
                        let _ = weak_empty.update(cx, |this, cx| {
                            this.open_new_local_sheet(window, cx);
                        });
                    }),
                ),
            );
        }

        for (idx, entry) in profiles.profiles.iter().enumerate() {
            let is_active = profiles.active_profile_id.as_deref() == Some(entry.id.as_str());
            let is_remote = matches!(entry.source, ProfileSource::Remote { .. });
            let usage = profiles.usages.get(&entry.id).cloned();

            let source_desc = match &entry.source {
                ProfileSource::Local => {
                    rust_i18n::t!("profiles.source_local", file = entry.file_name).into_owned()
                }
                ProfileSource::Remote { url, .. } => {
                    rust_i18n::t!("profiles.source_remote", url = url).into_owned()
                }
            };

            let active_label = rust_i18n::t!("profiles.status.active").into_owned();
            let inactive_label = rust_i18n::t!("profiles.status.inactive").into_owned();

            let header_activate_cmd = self.commands.clone();
            let header_activate_id = entry.id.clone();

            let remote_interval_mins = match &entry.source {
                ProfileSource::Remote {
                    update_interval_mins,
                    ..
                } => update_interval_mins.filter(|&mins| mins > 0),
                ProfileSource::Local => None,
            };

            let mut title_row = div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(tokens.on_surface)
                        .child(entry.name.clone()),
                );

            if let Some(mins) = remote_interval_mins {
                title_row = title_row.child(
                    div()
                        .flex_none()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .bg(tokens.surface_container_high)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.on_surface_variant)
                        .child(format_update_interval(mins)),
                );
            }

            if entry.merge_file_name.is_some() {
                title_row = title_row.child(
                    div()
                        .flex_none()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .bg(tokens.secondary_container)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.on_secondary_container)
                        .child(rust_i18n::t!("profiles.badge.merge").into_owned()),
                );
            }

            if entry.script_file_name.is_some() {
                title_row = title_row.child(
                    div()
                        .flex_none()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .bg(tokens.tertiary_container)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tokens.on_tertiary_container)
                        .child(rust_i18n::t!("profiles.badge.script").into_owned()),
                );
            }

            let header = div()
                .id(("profile-card-header", idx))
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .when(!is_active, |el| {
                    el.cursor_pointer().on_click(move |_, _, _| {
                        header_activate_cmd.activate_profile(header_activate_id.clone());
                    })
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(title_row)
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(tokens.on_surface_variant)
                                .child(source_desc),
                        ),
                )
                .child(div().flex_none().child(if is_active {
                    HealthIndicator::new(KernelHealthState::Running).label(active_label.clone())
                } else {
                    HealthIndicator::new(KernelHealthState::Stopped).label(inactive_label)
                }));

            let activate_cmd = self.commands.clone();
            let activate_id = entry.id.clone();

            let mut left_actions = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child({
                    let mut btn = Button::new(
                        ("profile-activate", idx),
                        if is_active {
                            active_label
                        } else {
                            rust_i18n::t!("profiles.activate_btn").into_owned()
                        },
                    )
                    .variant(if is_active {
                        ButtonVariant::FilledTonal
                    } else {
                        ButtonVariant::Filled
                    })
                    .disabled(is_active)
                    .on_activate(move |_, _| {
                        activate_cmd.activate_profile(activate_id.clone());
                    });
                    if is_active {
                        btn = btn.leading_icon(symbol_icon(Symbol::CHECK));
                    }
                    btn
                });

            if is_remote {
                let is_refreshing = self.is_profile_refreshing_in_slice(&entry.id, &profiles);
                let weak_refresh = cx.weak_entity();
                let refresh_id = entry.id.clone();
                let refresh_name = entry.name.clone();
                left_actions = left_actions.child(
                    Button::new(
                        ("profile-refresh", idx),
                        rust_i18n::t!("common.refresh").into_owned(),
                    )
                    .variant(ButtonVariant::Outlined)
                    .leading_icon(symbol_icon(Symbol::REFRESH))
                    .loading(is_refreshing)
                    .on_activate(move |window, cx| {
                        let _ = weak_refresh.update(cx, |this, cx| {
                            this.refresh_profile(
                                refresh_id.clone(),
                                refresh_name.clone(),
                                window,
                                cx,
                            );
                        });
                    }),
                );
            }

            let weak_workbench = cx.weak_entity();
            let workbench_id = entry.id.clone();
            left_actions = left_actions.child(
                Button::new(
                    ("profile-overrides", idx),
                    rust_i18n::t!("profiles.overrides_btn").into_owned(),
                )
                .variant(ButtonVariant::Outlined)
                .leading_icon(symbol_icon(Symbol::CODE))
                .on_activate(move |window, cx| {
                    let _ = weak_workbench.update(cx, |this, cx| {
                        this.open_profile_workbench(
                            &workbench_id,
                            OverrideWorkbenchTab::RawYaml,
                            window,
                            cx,
                        );
                    });
                }),
            );

            let total_profiles = profiles.profiles.len();
            let weak_move_up = cx.weak_entity();
            let move_up_btn = IconButton::new(
                ("profile-move-up", idx),
                rust_i18n::t!("profiles.move_up_btn").into_owned(),
                symbol_icon(Symbol::ARROW_UPWARD),
            )
            .disabled(idx == 0)
            .on_activate(move |_, cx| {
                let _ = weak_move_up.update(cx, |this, cx| {
                    this.move_profile(idx, -1, cx);
                });
            });

            let weak_move_down = cx.weak_entity();
            let move_down_btn = IconButton::new(
                ("profile-move-down", idx),
                rust_i18n::t!("profiles.move_down_btn").into_owned(),
                symbol_icon(Symbol::ARROW_DOWNWARD),
            )
            .disabled(idx + 1 >= total_profiles)
            .on_activate(move |_, cx| {
                let _ = weak_move_down.update(cx, |this, cx| {
                    this.move_profile(idx, 1, cx);
                });
            });

            let copy_url_btn = is_remote.then(|| {
                let weak_copy = cx.weak_entity();
                let copy_id = entry.id.clone();
                IconButton::new(
                    ("profile-copy-url", idx),
                    rust_i18n::t!("profiles.copy_url_btn").into_owned(),
                    symbol_icon(Symbol::CONTENT_COPY),
                )
                .on_activate(move |_, cx| {
                    let _ = weak_copy.update(cx, |this, cx| {
                        this.copy_profile_url(&copy_id, cx);
                    });
                })
            });

            let weak_meta = cx.weak_entity();
            let meta_id = entry.id.clone();
            let meta_btn = IconButton::new(
                ("profile-meta", idx),
                rust_i18n::t!("profiles.meta_btn").into_owned(),
                symbol_icon(Symbol::EDIT),
            )
            .on_activate(move |window, cx| {
                let _ = weak_meta.update(cx, |this, cx| {
                    this.open_profile_meta(&meta_id, window, cx);
                });
            });

            let weak_external = cx.weak_entity();
            let external_id = entry.id.clone();
            let open_external_btn = IconButton::new(
                ("profile-open-external", idx),
                rust_i18n::t!("profiles.open_external_btn").into_owned(),
                symbol_icon(Symbol::OPEN_IN_NEW),
            )
            .on_activate(move |window, cx| {
                let _ = weak_external.update(cx, |this, cx| {
                    this.open_profile_externally(&external_id, window, cx);
                });
            });

            let weak_delete = cx.weak_entity();
            let delete_id = entry.id.clone();
            let delete_btn = IconButton::new(
                ("profile-delete", idx),
                rust_i18n::t!("profiles.delete_btn").into_owned(),
                symbol_icon(Symbol::DELETE),
            )
            .tone(SemanticTone::Danger)
            .on_activate(move |window, cx| {
                let _ = weak_delete.update(cx, |this, cx| {
                    this.open_delete_confirm(&delete_id, window, cx);
                });
            });

            let right_actions = div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .when_some(copy_url_btn, |row, btn| row.child(btn))
                .child(move_up_btn)
                .child(move_down_btn)
                .child(meta_btn)
                .child(open_external_btn)
                .child(delete_btn);

            let actions = div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(left_actions)
                .child(right_actions);

            let mut card = div()
                .id(("profile-card", idx))
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .p(px(16.0))
                .rounded(px(16.0))
                .bg(if is_active {
                    tokens.surface_container
                } else {
                    tokens.surface_container_low
                })
                .border_1()
                .border_color(if is_active {
                    tokens.primary
                } else {
                    tokens.outline_variant
                })
                .child(header);

            if let Some(u) = usage.as_ref() {
                card = card.child(render_usage_section(idx, u, now_unix, &tokens));
            }

            card = card.child(actions);
            root = root.child(card);
        }

        root
    }
}

fn render_usage_section(
    idx: usize,
    usage: &ProfileUsage,
    now_unix: i64,
    tokens: &verve_ui_kit::ThemeTokens,
) -> impl IntoElement {
    let used_bytes = usage.upload_bytes.saturating_add(usage.download_bytes);
    let mut section = div().w_full().flex().flex_col().gap(px(6.0));

    if let (Some(total), Some(fraction)) = (usage.total_bytes, compute_quota_fraction(usage)) {
        let percent = format!("{:.0}%", fraction * 100.0);
        section = section
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_surface)
                            .child(
                                rust_i18n::t!(
                                    "profiles.quota_used_total",
                                    used = format_bytes(used_bytes),
                                    total = format_bytes(total)
                                )
                                .into_owned(),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_surface_variant)
                            .child(percent),
                    ),
            )
            .child(
                LinearProgress::new(
                    ("profile-quota-progress", idx),
                    rust_i18n::t!("profiles.quota_label").into_owned(),
                )
                .value(fraction)
                .tone(quota_tone(fraction)),
            );
    } else {
        section = section.child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(tokens.on_surface_variant)
                .child(
                    rust_i18n::t!("profiles.quota_unlimited", used = format_bytes(used_bytes))
                        .into_owned(),
                ),
        );
    }

    let expiry_status = classify_expiration(usage.expire_unix_secs, now_unix);
    let (expiry_text, expiry_color, expiry_weight) = match (expiry_status, usage.expire_unix_secs) {
        (ExpirationStatus::Never, _) => (
            rust_i18n::t!(
                "profiles.expires_label",
                date = rust_i18n::t!("common.never").into_owned()
            )
            .into_owned(),
            tokens.on_surface_variant,
            FontWeight::NORMAL,
        ),
        (ExpirationStatus::Expired, Some(expire)) => (
            rust_i18n::t!("profiles.expired_label", date = format_unix_date(expire)).into_owned(),
            tokens.error,
            FontWeight::MEDIUM,
        ),
        (ExpirationStatus::ExpiringSoon, Some(expire)) => (
            rust_i18n::t!("profiles.expires_label", date = format_unix_date(expire)).into_owned(),
            tokens.tertiary,
            FontWeight::MEDIUM,
        ),
        (_, Some(expire)) => (
            rust_i18n::t!("profiles.expires_label", date = format_unix_date(expire)).into_owned(),
            tokens.on_surface_variant,
            FontWeight::NORMAL,
        ),
        (_, None) => (
            rust_i18n::t!(
                "profiles.expires_label",
                date = rust_i18n::t!("common.never").into_owned()
            )
            .into_owned(),
            tokens.on_surface_variant,
            FontWeight::NORMAL,
        ),
    };

    let updated_text = rust_i18n::t!(
        "profiles.updated_at_label",
        time = format_unix_datetime(usage.updated_at_unix_secs)
    )
    .into_owned();

    section.child(
        div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(16.0))
            .child(
                div()
                    .text_xs()
                    .font_weight(expiry_weight)
                    .text_color(expiry_color)
                    .child(expiry_text),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(tokens.on_surface_variant)
                    .child(updated_text),
            ),
    )
}

struct ProfileDetailSheet {
    entry: ProfileEntry,
    usage: Option<ProfileUsage>,
    active: bool,
    scroll: ScrollHandle,
}

impl Render for ProfileDetailSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let now_unix = current_unix_secs();

        let source_label = match &self.entry.source {
            ProfileSource::Local => rust_i18n::t!("profiles.sheet.source_local").into_owned(),
            ProfileSource::Remote {
                url,
                update_interval_mins,
                ..
            } => rust_i18n::t!(
                "profiles.sheet.source_remote",
                url = url,
                mins = update_interval_mins.unwrap_or(0)
            )
            .into_owned(),
        };

        let none_label = rust_i18n::t!("common.none").into_owned();
        let status_label = if self.active {
            rust_i18n::t!("profiles.status.active").into_owned()
        } else {
            rust_i18n::t!("profiles.status.inactive").into_owned()
        };

        let mut content = div()
            .id("profile-detail-sheet")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(MetricTile::new(
                rust_i18n::t!("profiles.sheet.profile_id").into_owned(),
                self.entry.id.clone(),
            ))
            .child(MetricTile::new(
                rust_i18n::t!("profiles.sheet.status").into_owned(),
                status_label,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(12.0))
                    .bg(tokens.surface_container)
                    .border_1()
                    .border_color(tokens.outline_variant)
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child(rust_i18n::t!("profiles.sheet.source").into_owned()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(tokens.on_surface)
                            .child(source_label),
                    ),
            )
            .child(MetricTile::new(
                rust_i18n::t!("profiles.sheet.yaml_file").into_owned(),
                self.entry.file_name.clone(),
            ))
            .child(MetricTile::new(
                rust_i18n::t!("profiles.sheet.merge_override").into_owned(),
                self.entry
                    .merge_file_name
                    .clone()
                    .unwrap_or_else(|| none_label.clone()),
            ))
            .child(MetricTile::new(
                rust_i18n::t!("profiles.sheet.script_override").into_owned(),
                self.entry.script_file_name.clone().unwrap_or(none_label),
            ));

        if let Some(u) = self.usage.as_ref() {
            let used_bytes = u.upload_bytes.saturating_add(u.download_bytes);
            let quota_value = match u.total_bytes.filter(|&b| b > 0) {
                Some(total) => format!("{} / {}", format_bytes(used_bytes), format_bytes(total)),
                None => format!(
                    "{} ({})",
                    format_bytes(used_bytes),
                    rust_i18n::t!("profiles.quota_unlimited_value").into_owned()
                ),
            };

            let expiry_status = classify_expiration(u.expire_unix_secs, now_unix);
            let expiry_value = match (expiry_status, u.expire_unix_secs) {
                (ExpirationStatus::Never, _) | (_, None) => {
                    rust_i18n::t!("common.never").into_owned()
                }
                (ExpirationStatus::Expired, Some(expire)) => {
                    rust_i18n::t!("profiles.expired_label", date = format_unix_date(expire))
                        .into_owned()
                }
                (_, Some(expire)) => format_unix_date(expire),
            };

            let usage_tile = MetricTile::new(
                rust_i18n::t!("profiles.sheet.traffic_quota").into_owned(),
                quota_value,
            )
            .sublabel(
                rust_i18n::t!(
                    "profiles.sheet.recorded_usage",
                    down = format_bytes(u.download_bytes),
                    up = format_bytes(u.upload_bytes)
                )
                .into_owned(),
            );
            if let Some(fraction) = compute_quota_fraction(u) {
                content = content.child(usage_tile).child(
                    LinearProgress::new(
                        "profile-detail-quota-progress",
                        rust_i18n::t!("profiles.quota_label").into_owned(),
                    )
                    .value(fraction)
                    .tone(quota_tone(fraction)),
                );
            } else {
                content = content.child(usage_tile);
            }

            let mut expires_tile = MetricTile::new(
                rust_i18n::t!("profiles.sheet.expires").into_owned(),
                expiry_value,
            );
            if expiry_status == ExpirationStatus::Expired {
                expires_tile = expires_tile.value_role(gpui_material::theme::ColorRole::Error);
            }

            content = content.child(expires_tile).child(MetricTile::new(
                rust_i18n::t!("profiles.sheet.last_updated").into_owned(),
                format_unix_datetime(u.updated_at_unix_secs),
            ));
        }

        content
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

        let full = compute_quota_fraction(&sample_usage(600, 400, Some(1_000))).unwrap();
        assert!((full - 1.0).abs() < 1e-6);

        // Over-quota usage and saturating u64 addition must clamp cleanly to 1.0.
        assert_eq!(
            compute_quota_fraction(&sample_usage(900, 900, Some(1_000))),
            Some(1.0)
        );
        assert_eq!(
            compute_quota_fraction(&sample_usage(u64::MAX, 100, Some(1_000))),
            Some(1.0)
        );
    }

    #[test]
    fn expiration_status_classifies_never_valid_soon_and_expired() {
        let now = 1_800_000_000_i64;
        assert_eq!(classify_expiration(None, now), ExpirationStatus::Never);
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
    fn subscription_url_validation_accepts_http_https_only() {
        assert!(is_valid_subscription_url(
            "https://sub.example.com/clash.yaml"
        ));
        assert!(is_valid_subscription_url("  http://127.0.0.1:8080/sub  "));
        assert!(is_valid_subscription_url("HTTPS://SUB.EXAMPLE.COM/get?t=1"));

        assert!(!is_valid_subscription_url(""));
        assert!(!is_valid_subscription_url("   "));
        assert!(!is_valid_subscription_url("https://"));
        assert!(!is_valid_subscription_url("http://   "));
        assert!(!is_valid_subscription_url("ftp://example.com/sub.yaml"));
        assert!(!is_valid_subscription_url("not-a-url"));
        assert!(!is_valid_subscription_url("https://example.com/has space"));
    }

    #[test]
    fn default_local_yaml_template_is_valid() {
        assert!(
            validate_profile_yaml(DEFAULT_LOCAL_YAML_TEMPLATE).is_ok(),
            "DEFAULT_LOCAL_YAML_TEMPLATE must pass verve_core::validate_profile_yaml"
        );
    }

    #[test]
    fn format_update_interval_formats_minutes_and_hours() {
        assert_eq!(format_update_interval(15), "15m");
        assert_eq!(format_update_interval(60), "60m");
        assert_eq!(format_update_interval(90), "90m");
        assert_eq!(format_update_interval(120), "2h");
        assert_eq!(format_update_interval(1440), "24h");
        assert_eq!(format_update_interval(150), "150m");
    }
}
