//! Scoped right-hand override workbench side sheet backed by [`verve_editor::CodeEditor`].
//!
//! Supports per-profile (`RawYaml` / `Merge` / `Script` / `RuntimePreview`) and global
//! (`GlobalMerge` / `GlobalScript` / `RuntimePreview`) editing, in-memory validation,
//! atomic Save & Apply with inline diagnostics + jump-to-line navigation, QuickJS console
//! output capture, Merge/Script trial runs with a per-key change summary, starter templates,
//! search/copy, and external OS editor launch.

mod exchange;
mod output_panel;
mod toolbar;
mod visual;

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use gpui::{
    App, ClipboardItem, Context, Entity, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Render, ScrollHandle, Styled, Subscription, Window, div, px,
};
use gpui_base::TestSupportExt as _;
use gpui_material::theme::CornerShape;
use gpui_material::{Banner, BannerColors, SemanticTone, Text};
use gpui_material_symbols::Symbol;
use verve_core::compiler::{
    AuthorityOwner, CompileDiagnostic, IgnoredFieldChange, StageLog, StageTrial,
    locate_override_path_line,
};
use verve_core::config::ProfileSource;
use verve_core::{DomainKind, OverrideTarget};
use verve_editor::{
    CodeEditor, EditorDiagnostic, EditorDiagnosticSeverity, EditorLanguage, EditorState,
    apply_diagnostics, clear_diagnostics, create_editor_state, editor_is_dirty,
    editor_is_large_document, is_large_document, jump_to_line, set_soft_wrap,
};
use verve_ui_kit::theme_tokens;

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::{symbol_icon, symbol_icon_filled};
use crate::shell::sheet_host::{ConfirmDialogSpec, ShellHandle};

/// Starter YAML Merge template inserted by the workbench Template action.
pub const STARTER_MERGE_YAML_TEMPLATE: &str =
    "prepend-rules:\n  - DOMAIN-SUFFIX,example.com,DIRECT\n";

/// Starter JavaScript override template inserted by the workbench Template action.
pub const STARTER_JS_SCRIPT_TEMPLATE: &str = "\
function main(config, profileName) {
  console.log(\"Applying script to\", profileName);
  return config;
}
";

/// Launches `path` in the host operating system's default associated editor or application.
pub fn open_file_in_os_editor(path: &Path) -> std::io::Result<()> {
    crate::shell::os_open::open_path(path).map_err(std::io::Error::other)
}

/// Converts backend [`CompileDiagnostic`] records into 1-based [`EditorDiagnostic`] markers.
pub fn map_compile_diagnostics(diagnostics: &[CompileDiagnostic]) -> Vec<EditorDiagnostic> {
    diagnostics
        .iter()
        .map(|diag| EditorDiagnostic {
            line: diag.line.unwrap_or(1).max(1),
            column: diag.column.filter(|&col| col > 0),
            severity: EditorDiagnosticSeverity::Error,
            message: diag.message.clone(),
            source: (!diag.stage.trim().is_empty()).then(|| diag.stage.clone()),
        })
        .collect()
}

/// Returns the localized settings category label for an [`AuthorityOwner`].
pub fn localize_authority_owner(owner: AuthorityOwner) -> String {
    match owner {
        AuthorityOwner::Network => {
            rust_i18n::t!("profiles.workbench.authority_owner_network").into_owned()
        }
        AuthorityOwner::Kernel => {
            rust_i18n::t!("profiles.workbench.authority_owner_kernel").into_owned()
        }
        AuthorityOwner::Dns => rust_i18n::t!("profiles.workbench.authority_owner_dns").into_owned(),
        AuthorityOwner::Tun => rust_i18n::t!("profiles.workbench.authority_owner_tun").into_owned(),
        AuthorityOwner::ExternalController => {
            rust_i18n::t!("profiles.workbench.authority_owner_external_controller").into_owned()
        }
        AuthorityOwner::CoreInvariant => {
            rust_i18n::t!("profiles.workbench.authority_owner_core_invariant").into_owned()
        }
    }
}

/// Formats a concise localized warning message describing why `change` is controlled by app settings.
pub fn format_ignored_change_message(change: &IgnoredFieldChange) -> String {
    let owner = localize_authority_owner(change.owner);
    if let Some(effective) = change.effective.as_ref() {
        rust_i18n::t!(
            "profiles.workbench.authority_warning_with_effective",
            owner = owner,
            effective = output_panel::describe_shape(effective)
        )
        .into_owned()
    } else if matches!(
        change.owner,
        AuthorityOwner::Network | AuthorityOwner::ExternalController
    ) {
        rust_i18n::t!(
            "profiles.workbench.authority_warning_stripped",
            owner = owner
        )
        .into_owned()
    } else {
        rust_i18n::t!(
            "profiles.workbench.authority_warning_generic",
            owner = owner
        )
        .into_owned()
    }
}

/// Filters `ignored` to entries belonging to `stage` and converts them into non-blocking 1-based
/// `Warning` [`EditorDiagnostic`] markers using best-effort source line lookup.
pub fn map_ignored_change_diagnostics(
    ignored: &[IgnoredFieldChange],
    stage: Option<&str>,
    source: &str,
) -> Vec<EditorDiagnostic> {
    ignored
        .iter()
        .filter(|entry| stage.is_none_or(|s| entry.stage == s))
        .map(|entry| {
            let line = entry
                .line
                .or_else(|| locate_override_path_line(&entry.stage, source, &entry.path))
                .unwrap_or(1)
                .max(1);
            EditorDiagnostic {
                line,
                column: None,
                severity: EditorDiagnosticSeverity::Warning,
                message: format!("{}: {}", entry.path, format_ignored_change_message(entry)),
                source: (!entry.stage.trim().is_empty()).then(|| entry.stage.clone()),
            }
        })
        .collect()
}

/// Editing scope opened inside [`OverrideWorkbenchSheet`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverrideWorkbenchScope {
    /// Per-profile Raw YAML, Merge YAML, JS Script, and read-only Active Runtime preview.
    Profile {
        /// Stable unique profile identifier.
        profile_id: String,
        /// Human-readable profile display name.
        profile_name: String,
    },
    /// Global Merge YAML, Global JS Script, and read-only Active Runtime preview.
    Global,
}

/// Active document tab inside [`OverrideWorkbenchSheet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverrideWorkbenchTab {
    /// Profile raw YAML (`profiles/<file>`).
    RawYaml,
    /// Per-profile declarative Merge YAML (`overrides/<id>.merge.yaml`).
    Merge,
    /// Per-profile JavaScript override script (`overrides/<id>.script.js`).
    Script,
    /// Global declarative Merge YAML (`overrides/global.merge.yaml`).
    GlobalMerge,
    /// Global JavaScript override script (`overrides/global.script.js`).
    GlobalScript,
    /// Read-only compiled runtime artifact (`runtime/active.yaml`).
    RuntimePreview,
}

impl OverrideWorkbenchTab {
    /// Returns `true` when this tab displays a read-only document.
    pub const fn is_readonly(self) -> bool {
        matches!(self, Self::RuntimePreview)
    }

    /// Returns the Tree-sitter [`EditorLanguage`] used to highlight this tab.
    pub const fn language(self) -> EditorLanguage {
        match self {
            Self::Script | Self::GlobalScript => EditorLanguage::JavaScript,
            Self::RawYaml | Self::Merge | Self::GlobalMerge | Self::RuntimePreview => {
                EditorLanguage::Yaml
            }
        }
    }

    /// Stable string identifier for segmented tab controls.
    pub const fn id_str(self) -> &'static str {
        match self {
            Self::RawYaml => "raw",
            Self::Merge => "merge",
            Self::Script => "script",
            Self::GlobalMerge => "global_merge",
            Self::GlobalScript => "global_script",
            Self::RuntimePreview => "runtime",
        }
    }

    /// Parses a tab identifier within `scope`.
    pub fn from_id_str(id: &str, scope: &OverrideWorkbenchScope) -> Option<Self> {
        match (scope, id) {
            (OverrideWorkbenchScope::Profile { .. }, "raw") => Some(Self::RawYaml),
            (OverrideWorkbenchScope::Profile { .. }, "merge") => Some(Self::Merge),
            (OverrideWorkbenchScope::Profile { .. }, "script") => Some(Self::Script),
            (OverrideWorkbenchScope::Global, "global_merge") => Some(Self::GlobalMerge),
            (OverrideWorkbenchScope::Global, "global_script") => Some(Self::GlobalScript),
            (_, "runtime") => Some(Self::RuntimePreview),
            _ => None,
        }
    }

    /// Returns `true` for override tabs that can be trial-run (Merge and Script).
    pub const fn supports_trial(self) -> bool {
        matches!(
            self,
            Self::Merge | Self::Script | Self::GlobalMerge | Self::GlobalScript
        )
    }

    /// Returns the compiler override stage name corresponding to this tab, if any.
    pub const fn stage_name(self) -> Option<&'static str> {
        match self {
            Self::Merge => Some("profile-merge"),
            Self::Script => Some("profile-script"),
            Self::GlobalMerge => Some("global-merge"),
            Self::GlobalScript => Some("global-script"),
            Self::RawYaml | Self::RuntimePreview => None,
        }
    }

    /// Returns the starter template snippet for Merge or Script tabs, if applicable.
    pub const fn starter_template(self) -> Option<&'static str> {
        match self {
            Self::Merge | Self::GlobalMerge => Some(STARTER_MERGE_YAML_TEMPLATE),
            Self::Script | Self::GlobalScript => Some(STARTER_JS_SCRIPT_TEMPLATE),
            Self::RawYaml | Self::RuntimePreview => None,
        }
    }

    /// Resolves the backend [`OverrideTarget`] corresponding to this tab and `scope`.
    pub fn override_target(self, scope: &OverrideWorkbenchScope) -> OverrideTarget {
        match (self, scope) {
            (Self::RawYaml, OverrideWorkbenchScope::Profile { profile_id, .. }) => {
                OverrideTarget::ProfileRaw(profile_id.clone())
            }
            (Self::Merge, OverrideWorkbenchScope::Profile { profile_id, .. }) => {
                OverrideTarget::ProfileMerge(profile_id.clone())
            }
            (Self::Script, OverrideWorkbenchScope::Profile { profile_id, .. }) => {
                OverrideTarget::ProfileScript(profile_id.clone())
            }
            (Self::GlobalMerge, _) => OverrideTarget::GlobalMerge,
            (Self::GlobalScript, _) => OverrideTarget::GlobalScript,
            (Self::RuntimePreview, _) => OverrideTarget::ActiveRuntimeYaml,
            (_, OverrideWorkbenchScope::Global) => OverrideTarget::GlobalMerge,
        }
    }

    fn normalize_for_scope(self, scope: &OverrideWorkbenchScope) -> Self {
        match scope {
            OverrideWorkbenchScope::Profile { .. } => match self {
                Self::RawYaml | Self::Merge | Self::Script | Self::RuntimePreview => self,
                Self::GlobalMerge | Self::GlobalScript => Self::RawYaml,
            },
            OverrideWorkbenchScope::Global => match self {
                Self::GlobalMerge | Self::GlobalScript | Self::RuntimePreview => self,
                Self::RawYaml | Self::Merge | Self::Script => Self::GlobalMerge,
            },
        }
    }
}

/// Active tab inside the embedded bottom Diagnostics & Script Console panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkbenchPanelTab {
    /// Structured compilation and kernel preflight diagnostics.
    #[default]
    Diagnostics,
    /// Captured compiler stage and QuickJS `console.*` output.
    Console,
    /// Per-key change summary of the latest trial run.
    TestRun,
}

/// In-flight workbench action driving `MorphLoader` placement on the toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum WorkbenchBusyAction {
    #[default]
    None,
    Saving,
    Validating,
    TrialRunning,
}

/// Native `verve-editor`-powered override workbench side sheet.
pub struct OverrideWorkbenchSheet {
    pub(super) scope: OverrideWorkbenchScope,
    pub(super) active_tab: OverrideWorkbenchTab,
    pub(super) store: Entity<UiStore>,
    pub(super) commands: CommandDispatcher,
    shell: Option<ShellHandle>,
    visual: Option<visual::Visual>,
    editor_state: Entity<EditorState>,
    _editor_sub: Subscription,
    saved_content: String,
    loaded_file_path: Option<PathBuf>,
    loaded_file_mtime: Option<SystemTime>,
    load_generation: u64,
    pub(super) loading: bool,
    pub(super) busy: bool,
    pub(super) busy_action: WorkbenchBusyAction,
    load_error: Option<String>,
    pub(super) diagnostics: Vec<CompileDiagnostic>,
    /// Other overrides that failed and were skipped (the configuration was still produced).
    pub(super) warnings: Vec<CompileDiagnostic>,
    /// App-controlled field edits attempted by the active override stage.
    pub(super) ignored_changes: Vec<IgnoredFieldChange>,
    pub(super) console_logs: Vec<StageLog>,
    pub(super) trial: Option<StageTrial>,
    pub(super) panel_open: bool,
    pub(super) panel_tab: WorkbenchPanelTab,
    pub(super) panel_scroll: ScrollHandle,
    pub(super) soft_wrap: bool,
    large_file_mode: bool,
    _store_sub: Subscription,
}

impl OverrideWorkbenchSheet {
    /// Creates an [`OverrideWorkbenchSheet`] scoped to a specific profile.
    pub fn for_profile(
        profile_id: String,
        profile_name: String,
        initial_tab: OverrideWorkbenchTab,
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let scope = OverrideWorkbenchScope::Profile {
            profile_id,
            profile_name,
        };
        Self::new_scoped(scope, initial_tab, store, commands, window, cx)
    }

    /// Creates an [`OverrideWorkbenchSheet`] scoped to global Merge and JS Script overrides.
    pub fn global(
        initial_tab: OverrideWorkbenchTab,
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_scoped(
            OverrideWorkbenchScope::Global,
            initial_tab,
            store,
            commands,
            window,
            cx,
        )
    }

    fn new_scoped(
        scope: OverrideWorkbenchScope,
        initial_tab: OverrideWorkbenchTab,
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let active_tab = initial_tab.normalize_for_scope(&scope);
        let profiles = store.read(cx).profiles().clone();
        let initial_logs = profiles.last_compile_logs.clone();
        let initial_diags = profiles.last_compile_diagnostics.clone();
        let initial_warnings = profiles.last_compile_skipped.clone();
        let active_stage = active_tab.stage_name();
        let initial_ignored: Vec<IgnoredFieldChange> = profiles
            .ignored_changes
            .iter()
            .filter(|entry| active_stage.is_some_and(|s| entry.stage == s))
            .cloned()
            .collect();
        let panel_open = !initial_diags.is_empty()
            || !initial_warnings.is_empty()
            || !initial_ignored.is_empty()
            || !initial_logs.is_empty();
        let panel_tab = if !initial_diags.is_empty()
            || !initial_warnings.is_empty()
            || !initial_ignored.is_empty()
        {
            WorkbenchPanelTab::Diagnostics
        } else if !initial_logs.is_empty() {
            WorkbenchPanelTab::Console
        } else {
            WorkbenchPanelTab::Diagnostics
        };

        let editor_state = create_editor_state(
            active_tab.language(),
            "",
            active_tab.is_readonly(),
            window,
            cx,
        );
        let editor_sub = cx.observe(&editor_state, |_, _, cx| cx.notify());

        let store_sub = cx.subscribe(&store, |_, _, ev: &DomainChanged, cx| {
            if matches!(ev.0, DomainKind::Profiles | DomainKind::Settings) {
                cx.notify();
            }
        });

        let mut sheet = Self {
            scope,
            active_tab,
            store,
            commands,
            shell: None,
            visual: None,
            editor_state,
            _editor_sub: editor_sub,
            saved_content: String::new(),
            loaded_file_path: None,
            loaded_file_mtime: None,
            load_generation: 0,
            loading: false,
            busy: false,
            busy_action: WorkbenchBusyAction::None,
            load_error: None,
            diagnostics: initial_diags,
            warnings: initial_warnings,
            ignored_changes: initial_ignored,
            console_logs: initial_logs,
            trial: None,
            panel_open,
            panel_tab,
            panel_scroll: ScrollHandle::new(),
            soft_wrap: false,
            large_file_mode: false,
            _store_sub: store_sub,
        };
        sheet.load_active_tab(window, cx);
        sheet
    }

    /// Attaches a [`ShellHandle`] so switching tabs with unsaved edits prompts via the shell's
    /// confirmation dialog instead of silently discarding modifications.
    pub fn with_shell(mut self, shell: ShellHandle) -> Self {
        self.shell = Some(shell);
        self
    }

    /// Returns the workbench scope (`Profile` or `Global`).
    pub fn scope(&self) -> &OverrideWorkbenchScope {
        &self.scope
    }

    /// Returns the currently active document tab.
    pub const fn active_tab(&self) -> OverrideWorkbenchTab {
        self.active_tab
    }

    /// Returns `true` while asynchronously loading the active tab's file content.
    pub const fn is_loading(&self) -> bool {
        self.loading
    }

    /// Returns `true` while an async Save & Apply or Validate operation is running.
    pub const fn is_busy(&self) -> bool {
        self.busy
    }

    /// Returns the latest compilation/preflight diagnostics displayed in the bottom panel.
    pub fn diagnostics(&self) -> &[CompileDiagnostic] {
        &self.diagnostics
    }

    /// Returns diagnostics of other overrides that were skipped during the latest compile.
    pub fn warnings(&self) -> &[CompileDiagnostic] {
        &self.warnings
    }

    /// Returns structured app-controlled field edits attempted by the active override stage.
    pub fn ignored_changes(&self) -> &[IgnoredFieldChange] {
        &self.ignored_changes
    }

    /// Returns the latest trial-run result, if any.
    pub fn trial(&self) -> Option<&StageTrial> {
        self.trial.as_ref()
    }

    /// Returns the latest captured stage and QuickJS `console.*` logs.
    pub fn console_logs(&self) -> &[StageLog] {
        &self.console_logs
    }

    /// Returns whether the bottom Diagnostics & Script Console panel is currently expanded.
    pub const fn panel_open(&self) -> bool {
        self.panel_open
    }

    /// Returns the active tab inside the bottom output panel.
    pub const fn panel_tab(&self) -> WorkbenchPanelTab {
        self.panel_tab
    }

    /// Returns the underlying `verve_editor::EditorState` entity.
    pub fn editor_state(&self) -> &Entity<EditorState> {
        &self.editor_state
    }

    /// Reads the current full text buffer from the embedded code editor.
    pub fn editor_text(&self, cx: &App) -> String {
        self.editor_state.read(cx).value().to_string()
    }

    /// Returns `true` when the active editable tab has unsaved edits relative to the last loaded
    /// or saved content, using zero-clone rope comparison.
    pub fn is_dirty(&self, cx: &App) -> bool {
        if self.loading || self.active_tab.is_readonly() {
            return false;
        }
        self.visual.as_ref().is_some_and(|v| v.pending(cx))
            || editor_is_dirty(&self.editor_state, &self.saved_content, cx)
    }

    /// Returns `true` when editing the `RawYaml` tab of a remote subscription profile whose raw
    /// YAML will be overwritten on the next remote refresh.
    pub fn is_remote_raw_yaml(&self, cx: &App) -> bool {
        if self.active_tab != OverrideWorkbenchTab::RawYaml {
            return false;
        }
        let OverrideWorkbenchScope::Profile { profile_id, .. } = &self.scope else {
            return false;
        };
        self.store
            .read(cx)
            .profiles()
            .profiles
            .iter()
            .find(|p| p.id == *profile_id)
            .is_some_and(|p| matches!(p.source, ProfileSource::Remote { .. }))
    }

    /// Returns the file modification timestamp captured when the current tab was loaded or saved.
    pub const fn loaded_file_mtime(&self) -> Option<SystemTime> {
        self.loaded_file_mtime
    }

    /// Returns `true` when the backing file on disk has been modified (or created) externally
    /// since this tab was last loaded or saved.
    pub fn has_external_disk_modification(&self) -> bool {
        let Some(path) = self.loaded_file_path.as_deref() else {
            return false;
        };
        let current_mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        match (self.loaded_file_mtime, current_mtime) {
            (Some(loaded), Some(current)) => current != loaded,
            (None, Some(_)) => true,
            _ => false,
        }
    }

    /// Reloads the active tab's contents from disk, prompting before discarding unsaved edits
    /// when a [`ShellHandle`] is attached and the buffer is dirty.
    pub fn reload_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.loading {
            return;
        }
        if self.is_dirty(cx)
            && let Some(shell) = self.shell.clone()
        {
            let weak = cx.weak_entity();
            shell.open_confirm(
                ConfirmDialogSpec::new(
                    rust_i18n::t!("common.unsaved_changes.title").into_owned(),
                    rust_i18n::t!("profiles.workbench.reload_unsaved_desc").into_owned(),
                    rust_i18n::t!("profiles.workbench.reload_btn").into_owned(),
                    move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.load_active_tab(window, cx);
                        });
                    },
                )
                .destructive(true),
                window,
                cx,
            );
            return;
        }
        self.load_active_tab(window, cx);
    }

    /// Replaces the current editor buffer programmatically (for editable tabs).
    pub fn set_editor_text(
        &mut self,
        text: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab.is_readonly() {
            return;
        }
        self.visual = None;
        let value = text.into();
        self.editor_state.update(cx, |state, cx| {
            state.set_value(value, window, cx);
        });
        cx.notify();
    }

    /// Switches to `tab` (normalized for the current scope) and asynchronously loads its contents.
    ///
    /// Ignores tab switches while an async Save/Validate/Trial operation is in flight (`self.busy`).
    /// When a [`ShellHandle`] is attached and the current tab has unsaved edits, opens a
    /// destructive confirmation dialog before discarding modifications.
    pub fn select_tab(
        &mut self,
        tab: OverrideWorkbenchTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let normalized = tab.normalize_for_scope(&self.scope);
        if self.active_tab == normalized {
            return;
        }
        if self.is_dirty(cx)
            && let Some(shell) = self.shell.clone()
        {
            let weak = cx.weak_entity();
            shell.open_confirm(
                ConfirmDialogSpec::new(
                    rust_i18n::t!("common.unsaved_changes.title").into_owned(),
                    rust_i18n::t!("profiles.workbench.switch_tab_unsaved_desc").into_owned(),
                    rust_i18n::t!("common.unsaved_changes.discard").into_owned(),
                    move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.apply_tab_switch(normalized, window, cx);
                        });
                    },
                )
                .destructive(true),
                window,
                cx,
            );
            return;
        }
        self.apply_tab_switch(normalized, window, cx);
    }

    fn apply_tab_switch(
        &mut self,
        normalized: OverrideWorkbenchTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.active_tab == normalized {
            return;
        }
        self.active_tab = normalized;
        self.saved_content.clear();
        self.loaded_file_path = None;
        self.loaded_file_mtime = None;
        self.load_error = None;
        self.large_file_mode = false;
        self.trial = None;
        let next_stage = normalized.stage_name();
        self.ignored_changes = self
            .store
            .read(cx)
            .profiles()
            .ignored_changes
            .iter()
            .filter(|entry| next_stage.is_some_and(|s| entry.stage == s))
            .cloned()
            .collect();
        if self.panel_tab == WorkbenchPanelTab::TestRun {
            self.panel_tab = WorkbenchPanelTab::Diagnostics;
        }
        self.editor_state = create_editor_state(
            normalized.language(),
            "",
            normalized.is_readonly(),
            window,
            cx,
        );
        self._editor_sub = cx.observe(&self.editor_state, |_, _, cx| cx.notify());
        self.load_active_tab(window, cx);
        cx.notify();
    }

    /// Inserts the starter Merge YAML or JS Script template into the editor buffer, prompting
    /// for confirmation first when unsaved edits are present and a [`ShellHandle`] is attached.
    pub fn apply_starter_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab.starter_template().is_none() {
            return;
        }
        if self.is_dirty(cx)
            && let Some(shell) = self.shell.clone()
        {
            let weak = cx.weak_entity();
            shell.open_confirm(
                ConfirmDialogSpec::new(
                    rust_i18n::t!("common.unsaved_changes.title").into_owned(),
                    rust_i18n::t!("profiles.workbench.template_unsaved_desc").into_owned(),
                    rust_i18n::t!("profiles.workbench.template_replace_btn").into_owned(),
                    move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.apply_starter_template_unchecked(window, cx);
                        });
                    },
                )
                .destructive(true),
                window,
                cx,
            );
            return;
        }
        self.apply_starter_template_unchecked(window, cx);
    }

    fn apply_starter_template_unchecked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(template) = self.active_tab.starter_template() else {
            return;
        };
        self.editor_state.update(cx, |state, cx| {
            state.set_value(template, window, cx);
        });
        clear_diagnostics(&self.editor_state, cx);
        cx.notify();
    }

    /// Opens the inline find bar inside `verve_editor::CodeEditor`.
    pub fn open_search(&mut self, cx: &mut Context<Self>) {
        self.editor_state.update(cx, |state, cx| {
            state.open_search(false, cx);
        });
        cx.notify();
    }

    /// Copies the current editor buffer to the OS clipboard and shows an info toast.
    pub fn copy_content(&mut self, cx: &mut Context<Self>) {
        let text = self.editor_text(cx);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.commands
            .notify_info(rust_i18n::t!("profiles.workbench.copied_toast").into_owned());
    }

    /// Resolves the active tab's file on disk and opens it in the host OS default editor.
    pub fn open_externally(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.active_tab.override_target(&self.scope);
        let commands = self.commands.clone();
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
    }

    /// Saves the current buffer atomically, compiles & validates it, updates diagnostics & console
    /// logs, and hot-reloads the kernel when applicable.
    ///
    /// If the backing file on disk was modified externally since it was loaded and a
    /// [`ShellHandle`] is attached, prompts for confirmation before overwriting.
    pub fn save_and_apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.loading || self.active_tab.is_readonly() {
            return;
        }
        if self.has_external_disk_modification()
            && let Some(shell) = self.shell.clone()
        {
            let weak = cx.weak_entity();
            shell.open_confirm(
                ConfirmDialogSpec::new(
                    rust_i18n::t!("profiles.workbench.external_conflict_title").into_owned(),
                    rust_i18n::t!("profiles.workbench.external_conflict_desc").into_owned(),
                    rust_i18n::t!("profiles.workbench.external_conflict_overwrite_btn")
                        .into_owned(),
                    move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.save_and_apply_unchecked(window, cx);
                        });
                    },
                )
                .destructive(true),
                window,
                cx,
            );
            return;
        }
        self.save_and_apply_unchecked(window, cx);
    }

    fn save_and_apply_unchecked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.loading || self.active_tab.is_readonly() {
            return;
        }
        let target = self.active_tab.override_target(&self.scope);
        let text = self.editor_text(cx);
        let saved_text = text.clone();
        let generation = self.load_generation;
        let commands = self.commands.clone();
        let weak = cx.weak_entity();

        self.busy = true;
        self.busy_action = WorkbenchBusyAction::Saving;
        self.load_error = None;
        cx.notify();

        window
            .spawn(cx, async move |cx| {
                let result = commands.save_override_content(target.clone(), text).await;
                let refreshed_path_mtime = if result.is_ok() {
                    commands
                        .resolve_override_file_path(target)
                        .await
                        .ok()
                        .map(|p| {
                            let mtime = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
                            (p, mtime)
                        })
                } else {
                    None
                };
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.busy = false;
                        this.busy_action = WorkbenchBusyAction::None;
                        match result {
                            Ok(report) => {
                                this.diagnostics = report.diagnostics.clone();
                                this.warnings = report.warnings.clone();
                                this.console_logs = report.logs.clone();
                                let stage = this.active_tab.stage_name();
                                this.ignored_changes = report
                                    .ignored_changes
                                    .iter()
                                    .filter(|entry| stage.is_some_and(|s| entry.stage == s))
                                    .cloned()
                                    .collect();
                                if this.load_generation == generation {
                                    this.saved_content = saved_text.clone();
                                    if let Some((path, mtime)) = refreshed_path_mtime {
                                        this.loaded_file_path = Some(path);
                                        this.loaded_file_mtime = mtime;
                                    }
                                    this.apply_editor_diagnostics(&saved_text, cx);
                                }
                                if !report.valid {
                                    this.panel_open = true;
                                    this.panel_tab = WorkbenchPanelTab::Diagnostics;
                                    this.commands.notify_error(
                                        rust_i18n::t!(
                                            "profiles.workbench.save_compile_error",
                                            count = report.diagnostics.len()
                                        )
                                        .into_owned(),
                                    );
                                } else if !report.warnings.is_empty() {
                                    this.panel_open = true;
                                    this.panel_tab = WorkbenchPanelTab::Diagnostics;
                                    this.commands.notify_info(
                                        rust_i18n::t!(
                                            "profiles.workbench.saved_with_skipped_toast",
                                            count = report.warnings.len()
                                        )
                                        .into_owned(),
                                    );
                                } else if !this.ignored_changes.is_empty() {
                                    this.panel_open = true;
                                    this.panel_tab = WorkbenchPanelTab::Diagnostics;
                                    this.commands.notify_info(
                                        rust_i18n::t!(
                                            "profiles.workbench.saved_with_ignored_toast",
                                            count = this.ignored_changes.len()
                                        )
                                        .into_owned(),
                                    );
                                } else {
                                    if !report.logs.is_empty() {
                                        this.panel_open = true;
                                        this.panel_tab = WorkbenchPanelTab::Console;
                                    }
                                    this.commands.notify_info(
                                        rust_i18n::t!("profiles.workbench.saved_toast")
                                            .into_owned(),
                                    );
                                }
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.load_error = Some(msg.clone());
                                this.commands.notify_error(msg);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    /// Runs an in-memory dry-run compilation of the current unsaved draft without writing to disk.
    pub fn validate_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.loading || self.active_tab.is_readonly() {
            return;
        }
        let target = self.active_tab.override_target(&self.scope);
        let profile_id = match &self.scope {
            OverrideWorkbenchScope::Profile { profile_id, .. } => Some(profile_id.clone()),
            OverrideWorkbenchScope::Global => None,
        };
        let text = self.editor_text(cx);
        let validated_text = text.clone();
        let generation = self.load_generation;
        let commands = self.commands.clone();
        let weak = cx.weak_entity();

        self.busy = true;
        self.busy_action = WorkbenchBusyAction::Validating;
        self.load_error = None;
        cx.notify();

        window
            .spawn(cx, async move |cx| {
                let result = commands
                    .preview_compile(profile_id, Some((target, text)))
                    .await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.busy = false;
                        this.busy_action = WorkbenchBusyAction::None;
                        match result {
                            Ok(report) => {
                                this.diagnostics = report.diagnostics.clone();
                                this.warnings = report.warnings.clone();
                                this.console_logs = report.logs.clone();
                                let stage = this.active_tab.stage_name();
                                this.ignored_changes = report
                                    .ignored_changes
                                    .iter()
                                    .filter(|entry| stage.is_some_and(|s| entry.stage == s))
                                    .cloned()
                                    .collect();
                                if this.load_generation == generation {
                                    this.apply_editor_diagnostics(&validated_text, cx);
                                }
                                if !report.valid {
                                    this.panel_open = true;
                                    this.panel_tab = WorkbenchPanelTab::Diagnostics;
                                    this.commands.notify_error(
                                        rust_i18n::t!(
                                            "profiles.workbench.validate_error_toast",
                                            count = report.diagnostics.len()
                                        )
                                        .into_owned(),
                                    );
                                } else if !report.warnings.is_empty() {
                                    this.panel_open = true;
                                    this.panel_tab = WorkbenchPanelTab::Diagnostics;
                                    this.commands.notify_info(
                                        rust_i18n::t!(
                                            "profiles.workbench.validate_with_skipped_toast",
                                            count = report.warnings.len()
                                        )
                                        .into_owned(),
                                    );
                                } else if !this.ignored_changes.is_empty() {
                                    this.panel_open = true;
                                    this.panel_tab = WorkbenchPanelTab::Diagnostics;
                                    this.commands.notify_info(
                                        rust_i18n::t!(
                                            "profiles.workbench.validate_with_ignored_toast",
                                            count = this.ignored_changes.len()
                                        )
                                        .into_owned(),
                                    );
                                } else {
                                    if !report.logs.is_empty() {
                                        this.panel_open = true;
                                        this.panel_tab = WorkbenchPanelTab::Console;
                                    }
                                    this.commands.notify_info(
                                        rust_i18n::t!("profiles.workbench.validate_ok_toast")
                                            .into_owned(),
                                    );
                                }
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.load_error = Some(msg.clone());
                                this.commands.notify_error(msg);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    /// Trial-runs the current (possibly unsaved) Merge / Script draft against the
    /// configuration as it stands just before this override, without writing anything, and
    /// shows the per-key change summary in the Test run panel.
    pub fn run_trial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.loading || !self.active_tab.supports_trial() {
            return;
        }
        let target = self.active_tab.override_target(&self.scope);
        let text = self.editor_text(cx);
        let trial_text = text.clone();
        let generation = self.load_generation;
        let commands = self.commands.clone();
        let weak = cx.weak_entity();

        self.busy = true;
        self.busy_action = WorkbenchBusyAction::TrialRunning;
        self.load_error = None;
        cx.notify();

        window
            .spawn(cx, async move |cx| {
                let result = commands.trial_override(target, text).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.busy = false;
                        this.busy_action = WorkbenchBusyAction::None;
                        match result {
                            Ok(trial) => {
                                this.console_logs = trial.logs.clone();
                                this.warnings = trial.skipped_before.clone();
                                this.diagnostics = trial.error.iter().cloned().collect();
                                this.ignored_changes = trial.ignored_changes.clone();
                                if this.load_generation == generation {
                                    this.apply_editor_diagnostics(&trial_text, cx);
                                }
                                match &trial.error {
                                    Some(err) => this.commands.notify_error(
                                        rust_i18n::t!(
                                            "profiles.workbench.test_run_error_toast",
                                            error = err.message.clone()
                                        )
                                        .into_owned(),
                                    ),
                                    None => this.commands.notify_info(
                                        rust_i18n::t!(
                                            "profiles.workbench.test_run_ok_toast",
                                            count = trial.changes.len()
                                        )
                                        .into_owned(),
                                    ),
                                }
                                this.trial = Some(trial);
                                this.panel_open = true;
                                this.panel_tab = WorkbenchPanelTab::TestRun;
                            }
                            Err(err) => {
                                let msg = crate::i18n::localize_core_error(&err);
                                this.load_error = Some(msg.clone());
                                this.commands.notify_error(msg);
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    /// Moves the editor caret to the line/column of the diagnostic at `index`.
    pub fn jump_to_diagnostic(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(diag) = self.diagnostics.get(index) else {
            return;
        };
        let line = diag.line.unwrap_or(1).max(1);
        let column = diag.column.filter(|&col| col > 0);
        jump_to_line(&self.editor_state, line, column, window, cx);
        cx.notify();
    }

    /// Moves the editor caret to the located line of the ignored app-controlled change at `index`.
    pub fn jump_to_ignored_change(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.ignored_changes.get(index) else {
            return;
        };
        let source = self.editor_text(cx);
        let line = entry
            .line
            .or_else(|| locate_override_path_line(&entry.stage, &source, &entry.path))
            .unwrap_or(1)
            .max(1);
        jump_to_line(&self.editor_state, line, None, window, cx);
        cx.notify();
    }

    fn apply_editor_diagnostics(&self, source: &str, cx: &mut Context<Self>) {
        let mut combined = map_compile_diagnostics(&self.diagnostics);
        combined.extend(map_ignored_change_diagnostics(
            &self.ignored_changes,
            self.active_tab.stage_name(),
            source,
        ));
        if combined.is_empty() {
            clear_diagnostics(&self.editor_state, cx);
        } else {
            apply_diagnostics(&self.editor_state, &combined, cx);
        }
    }

    /// Clears captured script console logs in the local workbench view.
    pub fn clear_console_logs(&mut self, cx: &mut Context<Self>) {
        if !self.console_logs.is_empty() {
            self.console_logs.clear();
            cx.notify();
        }
    }

    /// Selects the active tab inside the bottom Diagnostics & Console panel.
    pub fn set_panel_tab(&mut self, tab: WorkbenchPanelTab, cx: &mut Context<Self>) {
        if self.panel_tab != tab || !self.panel_open {
            self.panel_tab = tab;
            self.panel_open = true;
            cx.notify();
        }
    }

    /// Returns `true` when soft word-wrapping is currently enabled in the editor.
    pub const fn is_soft_wrap(&self) -> bool {
        self.soft_wrap
    }

    /// Returns `true` when the active document exceeds large-file thresholds and uses
    /// zero-AST viewport highlighting.
    pub const fn is_large_file_mode(&self) -> bool {
        self.large_file_mode
    }

    /// Returns `true` when the active document exceeds large-file thresholds and uses
    /// zero-AST viewport highlighting (soft-wrap is disabled for large documents).
    pub fn is_large_document(&self, cx: &App) -> bool {
        self.large_file_mode || editor_is_large_document(&self.editor_state, cx)
    }

    /// Toggles soft word-wrapping in the embedded `verve-editor` (ignored on large documents
    /// to avoid DirectWrite O(N) layout stalls).
    pub fn toggle_soft_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_large_document(cx) {
            self.soft_wrap = false;
            set_soft_wrap(&self.editor_state, false, window, cx);
            cx.notify();
            return;
        }
        self.soft_wrap = !self.soft_wrap;
        set_soft_wrap(&self.editor_state, self.soft_wrap, window, cx);
        cx.notify();
    }

    /// Toggles collapse/expand state of the bottom Diagnostics & Console panel.
    pub fn toggle_panel(&mut self, cx: &mut Context<Self>) {
        self.panel_open = !self.panel_open;
        cx.notify();
    }

    fn load_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.visual = None;
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        let tab = self.active_tab;
        let target = tab.override_target(&self.scope);
        let commands = self.commands.clone();
        let weak = cx.weak_entity();

        self.loading = true;
        self.load_error = None;
        cx.notify();

        window
            .spawn(cx, async move |cx| {
                let result = commands.read_override_content(target.clone()).await;
                let path_and_mtime =
                    commands
                        .resolve_override_file_path(target)
                        .await
                        .ok()
                        .map(|p| {
                            let mtime = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
                            (p, mtime)
                        });
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if this.load_generation != generation {
                            return;
                        }
                        this.loading = false;
                        match result {
                            Ok(content) => {
                                this.saved_content = content.clone();
                                if let Some((path, mtime)) = path_and_mtime {
                                    this.loaded_file_path = Some(path);
                                    this.loaded_file_mtime = mtime;
                                } else {
                                    this.loaded_file_path = None;
                                    this.loaded_file_mtime = None;
                                }
                                this.large_file_mode = is_large_document(&content);
                                if this.large_file_mode {
                                    this.soft_wrap = false;
                                }
                                this.editor_state = create_editor_state(
                                    tab.language(),
                                    content.clone(),
                                    tab.is_readonly(),
                                    window,
                                    cx,
                                );
                                this._editor_sub =
                                    cx.observe(&this.editor_state, |_, _, cx| cx.notify());
                                if this.soft_wrap {
                                    set_soft_wrap(&this.editor_state, true, window, cx);
                                }
                                let warnings = map_ignored_change_diagnostics(
                                    &this.ignored_changes,
                                    tab.stage_name(),
                                    &content,
                                );
                                if warnings.is_empty() {
                                    clear_diagnostics(&this.editor_state, cx);
                                } else {
                                    apply_diagnostics(&this.editor_state, &warnings, cx);
                                }
                            }
                            Err(err) => {
                                this.load_error = Some(crate::i18n::localize_core_error(&err));
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }
}

impl Render for OverrideWorkbenchSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        if let Some(v) = &self.visual {
            return v.render(self.is_remote_raw_yaml(cx), cx).into_any_element();
        }
        let readonly = self.active_tab.is_readonly();
        let editor_label = rust_i18n::t!("profiles.workbench.editor_aria_label").into_owned();

        let save_weak = cx.weak_entity();
        let mut root = div()
            .id("override-workbench-sheet")
            .test_support()
            .size_full()
            .pt(px(4.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                let primary_mod = if cfg!(target_os = "macos") {
                    ev.keystroke.modifiers.platform && !ev.keystroke.modifiers.control
                } else {
                    ev.keystroke.modifiers.control && !ev.keystroke.modifiers.platform
                };
                if primary_mod
                    && !ev.keystroke.modifiers.alt
                    && !ev.keystroke.modifiers.shift
                    && ev.keystroke.key.eq_ignore_ascii_case("s")
                {
                    let _ = save_weak.update(cx, |this, cx| {
                        this.save_and_apply(window, cx);
                    });
                    cx.stop_propagation();
                }
            })
            .child(self.render_tab_bar(cx))
            .child(self.render_toolbar(cx));

        if self.is_remote_raw_yaml(cx) {
            root = root.child(
                Banner::new(
                    "workbench-remote-raw-warning",
                    rust_i18n::t!("profiles.workbench.remote_raw_warning").into_owned(),
                )
                .tone(SemanticTone::Warning)
                .shape(CornerShape::Radii([16.0; 4]))
                .colors(BannerColors {
                    border: Some(gpui::transparent_black()),
                    ..Default::default()
                })
                .icon(symbol_icon(Symbol::SYNC_PROBLEM)),
            );
        }

        if let Some(err) = self.load_error.as_ref() {
            root = root.child(
                div()
                    .id("workbench-load-error")
                    .w_full()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(16.0))
                    .bg(tokens.error_container)
                    .text_color(tokens.on_error_container)
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_none()
                            .pt(px(1.0))
                            .text_color(tokens.error)
                            .child(symbol_icon_filled(Symbol::ERROR).size(px(18.0))),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Text::body_small(err.clone())
                                .wrap()
                                .color_override(tokens.on_error_container),
                        ),
                    ),
            );
        }

        root = root
            .child(
                div()
                    .flex_1()
                    .min_h(px(300.0))
                    .w_full()
                    .rounded(px(16.0))
                    .overflow_hidden()
                    .child(
                        CodeEditor::new("verve-workbench-editor", &self.editor_state)
                            .readonly(readonly)
                            .aria_label(editor_label)
                            .min_h(px(300.0)),
                    ),
            )
            .child(self.render_output_panel(cx));

        root.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use verve_core::compiler::{CompileContext, CompilerPipeline, QuickJsScriptEngine};

    use super::*;

    #[test]
    fn maps_compile_diagnostics_to_one_based_editor_diagnostics() {
        let input = vec![
            CompileDiagnostic {
                stage: "profile-script".into(),
                line: Some(4),
                column: Some(9),
                message: "ReferenceError: x is not defined".into(),
            },
            CompileDiagnostic {
                stage: "".into(),
                line: Some(0),
                column: Some(0),
                message: "fallback to line 1".into(),
            },
            CompileDiagnostic {
                stage: "preflight".into(),
                line: None,
                column: None,
                message: "invalid rule target".into(),
            },
        ];

        let mapped = map_compile_diagnostics(&input);
        assert_eq!(mapped.len(), 3);
        assert_eq!(mapped[0].line, 4);
        assert_eq!(mapped[0].column, Some(9));
        assert_eq!(mapped[1].line, 1);
        assert_eq!(mapped[1].column, None);
        assert_eq!(mapped[2].source.as_deref(), Some("preflight"));
    }

    #[test]
    fn starter_templates_compile_cleanly_through_pipeline() {
        let pipeline = CompilerPipeline::new(std::sync::Arc::new(QuickJsScriptEngine));
        let ctx = CompileContext {
            inbound_policy: Default::default(),
            profile_name: "demo".into(),
            profile_merge_yaml: Some(STARTER_MERGE_YAML_TEMPLATE.to_owned()),
            profile_script: Some(STARTER_JS_SCRIPT_TEMPLATE.to_owned()),
            global_merge_yaml: None,
            global_script: None,
            quick_rules: Vec::new(),
            runtime: verve_core::compiler::RuntimeInjectionConfig {
                mixed_port: 7897,
                allow_lan: false,
                ipv6: false,
                mode: verve_core::kernel::ProxyMode::Rule,
                log_level: verve_core::kernel::LogLevel::Info,
                control_endpoint: verve_core::kernel::ControlEndpoint::default_for_session(
                    "template-test",
                ),
                tun_enabled: false,
                tun: verve_core::compiler::TunInjectionConfig::default(),
                unified_delay: false,
                tcp_concurrent: true,
                sniffer_mode: None,
                find_process_mode: verve_core::config::DEFAULT_FIND_PROCESS_MODE.to_owned(),
                dns: verve_core::config::DnsConfig::default(),
                external_controller: verve_core::config::ExternalControllerConfig::default(),
            },
        };

        let report = pipeline.compile_report("rules:\n  - MATCH,DIRECT\n", &ctx);
        assert!(report.diagnostics.is_empty());
        assert!(
            report
                .logs
                .iter()
                .any(|log| log.message.contains("Applying script to demo"))
        );
    }

    #[test]
    fn workbench_tab_targets_and_languages_match_scope() {
        let profile_scope = OverrideWorkbenchScope::Profile {
            profile_id: "p1".into(),
            profile_name: "Work".into(),
        };
        assert_eq!(
            OverrideWorkbenchTab::RawYaml.override_target(&profile_scope),
            OverrideTarget::ProfileRaw("p1".into())
        );
        assert_eq!(
            OverrideWorkbenchTab::Merge.override_target(&profile_scope),
            OverrideTarget::ProfileMerge("p1".into())
        );
        assert_eq!(
            OverrideWorkbenchTab::Script.override_target(&profile_scope),
            OverrideTarget::ProfileScript("p1".into())
        );
        assert_eq!(
            OverrideWorkbenchTab::RuntimePreview.override_target(&profile_scope),
            OverrideTarget::ActiveRuntimeYaml
        );
        assert!(OverrideWorkbenchTab::Script.supports_trial());
        assert!(OverrideWorkbenchTab::GlobalMerge.supports_trial());
        assert!(!OverrideWorkbenchTab::RawYaml.supports_trial());
        assert!(!OverrideWorkbenchTab::RuntimePreview.supports_trial());
    }
}
