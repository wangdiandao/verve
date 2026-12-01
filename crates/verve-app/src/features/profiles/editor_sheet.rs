//! Scoped right-hand override workbench side sheet backed by [`verve_editor::CodeEditor`].
//!
//! Supports per-profile (`RawYaml` / `Merge` / `Script` / `RuntimePreview`) and global
//! (`GlobalMerge` / `GlobalScript` / `RuntimePreview`) editing, in-memory validation,
//! atomic Save & Apply with inline diagnostics + jump-to-line navigation, QuickJS console
//! output capture, starter templates, search/copy, and external OS editor launch.

use std::path::Path;

use gpui::{
    App, ClipboardItem, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, ScrollHandle, StatefulInteractiveElement, Styled, Subscription, Window,
    div, prelude::FluentBuilder, px,
};
use gpui_base::TestSupportExt as _;
use gpui_material::{
    Banner, Button, ButtonGroup, ButtonGroupItem, ButtonGroupSelection, ButtonVariant, Divider,
    IconButton, IconToggleButton, SemanticTone, Switch,
};
use gpui_material_symbols::Symbol;
use verve_core::compiler::{CompileDiagnostic, StageLog};
use verve_core::{DomainKind, OverrideTarget};
use verve_editor::{
    CodeEditor, EditorDiagnostic, EditorDiagnosticSeverity, EditorLanguage, EditorState,
    apply_diagnostics, clear_diagnostics, create_editor_state, is_large_document, jump_to_line,
    set_soft_wrap,
};
use verve_ui_kit::theme_tokens;

use crate::bridge::{CommandDispatcher, DomainChanged, UiStore};
use crate::shell::nav::symbol_icon;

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
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(path)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(path).spawn()?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(path).spawn()?;
        Ok(())
    }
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
}

/// Native `verve-editor`-powered override workbench side sheet.
pub struct OverrideWorkbenchSheet {
    scope: OverrideWorkbenchScope,
    active_tab: OverrideWorkbenchTab,
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    editor_state: Entity<EditorState>,
    load_generation: u64,
    loading: bool,
    busy: bool,
    load_error: Option<String>,
    diagnostics: Vec<CompileDiagnostic>,
    console_logs: Vec<StageLog>,
    panel_open: bool,
    panel_tab: WorkbenchPanelTab,
    panel_scroll: ScrollHandle,
    soft_wrap: bool,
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
        let panel_tab = if !initial_diags.is_empty() {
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
            editor_state,
            load_generation: 0,
            loading: false,
            busy: false,
            load_error: None,
            diagnostics: initial_diags,
            console_logs: initial_logs,
            panel_open: true,
            panel_tab,
            panel_scroll: ScrollHandle::new(),
            soft_wrap: false,
            large_file_mode: false,
            _store_sub: store_sub,
        };
        sheet.load_active_tab(window, cx);
        sheet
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
        let value = text.into();
        self.editor_state.update(cx, |state, cx| {
            state.set_value(value, window, cx);
        });
        cx.notify();
    }

    /// Switches to `tab` (normalized for the current scope) and asynchronously loads its contents.
    pub fn select_tab(
        &mut self,
        tab: OverrideWorkbenchTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let normalized = tab.normalize_for_scope(&self.scope);
        if self.active_tab == normalized {
            return;
        }
        self.active_tab = normalized;
        self.load_error = None;
        self.large_file_mode = false;
        self.editor_state = create_editor_state(
            normalized.language(),
            "",
            normalized.is_readonly(),
            window,
            cx,
        );
        self.load_active_tab(window, cx);
        cx.notify();
    }

    /// Inserts the starter Merge YAML or JS Script template into the editor buffer.
    pub fn apply_starter_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                        commands.notify_error(err.to_string());
                    }
                }
            })
            .detach();
    }

    /// Saves the current buffer atomically, compiles & validates it, updates diagnostics & console
    /// logs, and hot-reloads the kernel when applicable.
    pub fn save_and_apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.loading || self.active_tab.is_readonly() {
            return;
        }
        let target = self.active_tab.override_target(&self.scope);
        let text = self.editor_text(cx);
        let generation = self.load_generation;
        let commands = self.commands.clone();
        let weak = cx.weak_entity();

        self.busy = true;
        self.load_error = None;
        cx.notify();

        window
            .spawn(cx, async move |cx| {
                let result = commands.save_override_content(target, text).await;
                let _ = cx.update(|_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.busy = false;
                        match result {
                            Ok(report) => {
                                this.diagnostics = report.diagnostics.clone();
                                this.console_logs = report.logs.clone();
                                if this.load_generation == generation {
                                    if report.diagnostics.is_empty() {
                                        clear_diagnostics(&this.editor_state, cx);
                                    } else {
                                        let mapped = map_compile_diagnostics(&report.diagnostics);
                                        apply_diagnostics(&this.editor_state, &mapped, cx);
                                    }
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
                                this.load_error = Some(err.to_string());
                                this.commands.notify_error(err.to_string());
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
        let generation = self.load_generation;
        let commands = self.commands.clone();
        let weak = cx.weak_entity();

        self.busy = true;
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
                        match result {
                            Ok(report) => {
                                this.diagnostics = report.diagnostics.clone();
                                this.console_logs = report.logs.clone();
                                if this.load_generation == generation {
                                    if report.diagnostics.is_empty() {
                                        clear_diagnostics(&this.editor_state, cx);
                                    } else {
                                        let mapped = map_compile_diagnostics(&report.diagnostics);
                                        apply_diagnostics(&this.editor_state, &mapped, cx);
                                    }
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
                                this.load_error = Some(err.to_string());
                                this.commands.notify_error(err.to_string());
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

    /// Toggles soft word-wrapping in the embedded `verve-editor`.
    pub fn toggle_soft_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                let result = commands.read_override_content(target).await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if this.load_generation != generation {
                            return;
                        }
                        this.loading = false;
                        match result {
                            Ok(content) => {
                                this.large_file_mode = is_large_document(&content);
                                if this.large_file_mode {
                                    this.soft_wrap = false;
                                }
                                this.editor_state = create_editor_state(
                                    tab.language(),
                                    content,
                                    tab.is_readonly(),
                                    window,
                                    cx,
                                );
                                if this.soft_wrap {
                                    set_soft_wrap(&this.editor_state, true, window, cx);
                                }
                                clear_diagnostics(&this.editor_state, cx);
                            }
                            Err(err) => {
                                this.load_error = Some(err.to_string());
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let profiles = self.store.read(cx).profiles().clone();
        let selected_id = self.active_tab.id_str();
        let scope_for_cb = self.scope.clone();
        let weak_tab = cx.weak_entity();

        let items: Vec<ButtonGroupItem> = match &self.scope {
            OverrideWorkbenchScope::Profile { .. } => vec![
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::RawYaml.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_raw").into_owned(),
                ),
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::Merge.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_merge").into_owned(),
                ),
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::Script.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_script").into_owned(),
                ),
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::RuntimePreview.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_runtime").into_owned(),
                ),
            ],
            OverrideWorkbenchScope::Global => vec![
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::GlobalMerge.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_global_merge").into_owned(),
                ),
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::GlobalScript.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_global_script").into_owned(),
                ),
                ButtonGroupItem::new(
                    OverrideWorkbenchTab::RuntimePreview.id_str(),
                    rust_i18n::t!("profiles.workbench.tab_runtime").into_owned(),
                ),
            ],
        };

        let switcher = ButtonGroup::connected(
            "workbench-tab-group",
            rust_i18n::t!("profiles.workbench.tabs_label").into_owned(),
            items,
        )
        .selection(ButtonGroupSelection::SingleRequired, [selected_id.into()])
        .on_change(move |selected, window, cx| {
            if let Some(first) = selected.first()
                && let Some(next) = OverrideWorkbenchTab::from_id_str(first.as_ref(), &scope_for_cb)
            {
                let _ = weak_tab.update(cx, |this, cx| {
                    this.select_tab(next, window, cx);
                });
            }
        });

        let mut row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(div().flex_1().min_w_0().child(switcher));

        match (&self.scope, self.active_tab) {
            (OverrideWorkbenchScope::Global, OverrideWorkbenchTab::GlobalMerge) => {
                let cmds = self.commands.clone();
                row = row.child(
                    div().flex_none().child(
                        Switch::new(
                            "workbench-global-merge-switch",
                            rust_i18n::t!("profiles.workbench.global_merge_toggle").into_owned(),
                            profiles.global_merge_enabled,
                        )
                        .on_change(move |enabled, _, _| {
                            cmds.set_global_overrides_enabled(Some(enabled), None);
                        }),
                    ),
                );
            }
            (OverrideWorkbenchScope::Global, OverrideWorkbenchTab::GlobalScript) => {
                let cmds = self.commands.clone();
                row = row.child(
                    div().flex_none().child(
                        Switch::new(
                            "workbench-global-script-switch",
                            rust_i18n::t!("profiles.workbench.global_script_toggle").into_owned(),
                            profiles.global_script_enabled,
                        )
                        .on_change(move |enabled, _, _| {
                            cmds.set_global_overrides_enabled(None, Some(enabled));
                        }),
                    ),
                );
            }
            _ => {}
        }

        row
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let readonly = self.active_tab.is_readonly();
        let controls_disabled = self.busy || self.loading;

        let mut left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0));

        if readonly {
            left = left.child(
                div()
                    .id("workbench-readonly-badge")
                    .test_support()
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(tokens.surface_container_high)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tokens.on_surface_variant)
                    .child(rust_i18n::t!("profiles.workbench.readonly_badge").into_owned()),
            );
        } else {
            let weak_save = cx.weak_entity();
            left = left.child(
                Button::new(
                    "workbench-save-btn",
                    rust_i18n::t!("profiles.workbench.save_apply_btn").into_owned(),
                )
                .variant(ButtonVariant::Filled)
                .leading_icon(symbol_icon(Symbol::SAVE))
                .disabled(controls_disabled)
                .on_activate(move |window, cx| {
                    let _ = weak_save.update(cx, |this, cx| {
                        this.save_and_apply(window, cx);
                    });
                }),
            );

            let weak_validate = cx.weak_entity();
            left = left.child(
                Button::new(
                    "workbench-validate-btn",
                    rust_i18n::t!("profiles.workbench.validate_btn").into_owned(),
                )
                .variant(ButtonVariant::FilledTonal)
                .leading_icon(symbol_icon(Symbol::PLAY_ARROW))
                .disabled(controls_disabled)
                .on_activate(move |window, cx| {
                    let _ = weak_validate.update(cx, |this, cx| {
                        this.validate_draft(window, cx);
                    });
                }),
            );

            if self.active_tab.starter_template().is_some() {
                let weak_tpl = cx.weak_entity();
                left = left.child(
                    Button::new(
                        "workbench-template-btn",
                        rust_i18n::t!("profiles.workbench.template_btn").into_owned(),
                    )
                    .variant(ButtonVariant::Text)
                    .leading_icon(symbol_icon(Symbol::CODE))
                    .disabled(controls_disabled)
                    .on_activate(move |window, cx| {
                        let _ = weak_tpl.update(cx, |this, cx| {
                            this.apply_starter_template(window, cx);
                        });
                    }),
                );
            }
        }

        let weak_search = cx.weak_entity();
        let weak_copy = cx.weak_entity();
        let weak_open = cx.weak_entity();

        let weak_wrap = cx.weak_entity();
        let right = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .child(
                IconToggleButton::standard(
                    "workbench-word-wrap-btn",
                    rust_i18n::t!("profiles.workbench.word_wrap_btn").into_owned(),
                    symbol_icon(Symbol::WRAP_TEXT),
                    self.soft_wrap,
                )
                .on_change(move |_, window, cx| {
                    let _ = weak_wrap.update(cx, |this, cx| {
                        this.toggle_soft_wrap(window, cx);
                    });
                }),
            )
            .child(
                IconButton::new(
                    "workbench-search-btn",
                    rust_i18n::t!("profiles.workbench.search_btn").into_owned(),
                    symbol_icon(Symbol::SEARCH),
                )
                .on_activate(move |_, cx| {
                    let _ = weak_search.update(cx, |this, cx| {
                        this.open_search(cx);
                    });
                }),
            )
            .child(
                IconButton::new(
                    "workbench-copy-btn",
                    rust_i18n::t!("profiles.workbench.copy_btn").into_owned(),
                    symbol_icon(Symbol::CONTENT_COPY),
                )
                .on_activate(move |_, cx| {
                    let _ = weak_copy.update(cx, |this, cx| {
                        this.copy_content(cx);
                    });
                }),
            )
            .child(
                IconButton::new(
                    "workbench-open-external-btn",
                    rust_i18n::t!("profiles.workbench.open_external_btn").into_owned(),
                    symbol_icon(Symbol::OPEN_IN_NEW),
                )
                .on_activate(move |window, cx| {
                    let _ = weak_open.update(cx, |this, cx| {
                        this.open_externally(window, cx);
                    });
                }),
            );

        div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(left)
            .child(right)
    }

    fn render_output_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let selected_panel = match self.panel_tab {
            WorkbenchPanelTab::Diagnostics => "diagnostics",
            WorkbenchPanelTab::Console => "console",
        };
        let weak_panel = cx.weak_entity();
        let panel_switcher = ButtonGroup::connected(
            "workbench-panel-tabs",
            rust_i18n::t!("profiles.workbench.panel_tabs_label").into_owned(),
            [
                ButtonGroupItem::new(
                    "diagnostics",
                    rust_i18n::t!(
                        "profiles.workbench.diagnostics_tab",
                        count = self.diagnostics.len()
                    )
                    .into_owned(),
                ),
                ButtonGroupItem::new(
                    "console",
                    rust_i18n::t!(
                        "profiles.workbench.console_tab",
                        count = self.console_logs.len()
                    )
                    .into_owned(),
                ),
            ],
        )
        .selection(
            ButtonGroupSelection::SingleRequired,
            [selected_panel.into()],
        )
        .on_change(move |selected, _, cx| {
            if let Some(first) = selected.first() {
                let next = match first.as_ref() {
                    "console" => WorkbenchPanelTab::Console,
                    _ => WorkbenchPanelTab::Diagnostics,
                };
                let _ = weak_panel.update(cx, |this, cx| {
                    this.set_panel_tab(next, cx);
                });
            }
        });

        let weak_toggle = cx.weak_entity();
        let mut right_controls = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0));

        if self.panel_tab == WorkbenchPanelTab::Console && !self.console_logs.is_empty() {
            let weak_clear = cx.weak_entity();
            right_controls = right_controls.child(
                Button::new(
                    "workbench-clear-console-btn",
                    rust_i18n::t!("profiles.workbench.clear_console_btn").into_owned(),
                )
                .variant(ButtonVariant::Text)
                .on_activate(move |_, cx| {
                    let _ = weak_clear.update(cx, |this, cx| {
                        this.clear_console_logs(cx);
                    });
                }),
            );
        }

        let toggle_label = if self.panel_open {
            rust_i18n::t!("profiles.workbench.collapse_panel_btn").into_owned()
        } else {
            rust_i18n::t!("profiles.workbench.expand_panel_btn").into_owned()
        };
        let toggle_icon = if self.panel_open {
            Symbol::EXPAND_MORE
        } else {
            Symbol::EXPAND_LESS
        };
        right_controls = right_controls.child(
            IconButton::new(
                "workbench-toggle-panel-btn",
                toggle_label,
                symbol_icon(toggle_icon),
            )
            .on_activate(move |_, cx| {
                let _ = weak_toggle.update(cx, |this, cx| {
                    this.toggle_panel(cx);
                });
            }),
        );

        let header = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(div().flex_1().min_w_0().child(panel_switcher))
            .child(right_controls);

        let mut container = div()
            .id("workbench-output-panel")
            .w_full()
            .flex_none()
            .rounded(px(12.0))
            .bg(tokens.surface_container)
            .border_1()
            .border_color(tokens.outline_variant)
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(header);

        if !self.panel_open {
            return container;
        }

        container = container.child(Divider::horizontal());

        let mut body = div()
            .id("workbench-output-scroll")
            .w_full()
            .max_h(px(180.0))
            .overflow_y_scroll()
            .track_scroll(&self.panel_scroll)
            .flex()
            .flex_col()
            .gap(px(6.0));

        match self.panel_tab {
            WorkbenchPanelTab::Diagnostics => {
                if self.diagnostics.is_empty() {
                    body = body.child(
                        div()
                            .py(px(6.0))
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child(rust_i18n::t!("profiles.workbench.no_diagnostics").into_owned()),
                    );
                } else {
                    for (idx, diag) in self.diagnostics.iter().enumerate() {
                        let weak_jump = cx.weak_entity();
                        let line_badge = match (diag.line, diag.column) {
                            (Some(line), Some(col)) => {
                                rust_i18n::t!("profiles.workbench.line_col", line = line, col = col)
                                    .into_owned()
                            }
                            (Some(line), None) => {
                                rust_i18n::t!("profiles.workbench.line_only", line = line)
                                    .into_owned()
                            }
                            _ => {
                                rust_i18n::t!("profiles.workbench.line_only", line = 1).into_owned()
                            }
                        };

                        let row = div()
                            .id(("workbench-diagnostic-row", idx))
                            .w_full()
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(tokens.surface_container_low)
                            .border_1()
                            .border_color(tokens.outline_variant)
                            .cursor_pointer()
                            .on_click(move |_, window, cx| {
                                let _ = weak_jump.update(cx, |this, cx| {
                                    this.jump_to_diagnostic(idx, window, cx);
                                });
                            })
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .when(!diag.stage.is_empty(), |el| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(6.0))
                                        .bg(tokens.error_container)
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(tokens.on_error_container)
                                        .child(diag.stage.clone()),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(6.0))
                                    .bg(tokens.surface_container_high)
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(tokens.on_surface_variant)
                                    .child(line_badge),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(tokens.on_surface)
                                    .child(diag.message.clone()),
                            );
                        body = body.child(row);
                    }
                }
            }
            WorkbenchPanelTab::Console => {
                if self.console_logs.is_empty() {
                    body = body.child(
                        div()
                            .py(px(6.0))
                            .text_xs()
                            .text_color(tokens.on_surface_variant)
                            .child(
                                rust_i18n::t!("profiles.workbench.no_console_logs").into_owned(),
                            ),
                    );
                } else {
                    for (idx, log) in self.console_logs.iter().enumerate() {
                        body = body.child(
                            div()
                                .id(("workbench-console-row", idx))
                                .w_full()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(tokens.surface_container_lowest)
                                .font_family("monospace")
                                .text_xs()
                                .text_color(tokens.on_surface)
                                .child(format!("[{}] {}", log.stage, log.message)),
                        );
                    }
                }
            }
        }

        container.child(body)
    }
}

impl Render for OverrideWorkbenchSheet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let readonly = self.active_tab.is_readonly();
        let editor_label = rust_i18n::t!("profiles.workbench.editor_aria_label").into_owned();

        let mut root = div()
            .id("override-workbench-sheet")
            .test_support()
            .size_full()
            .pt(px(8.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(self.render_tab_bar(cx))
            .child(self.render_toolbar(cx));

        if let Some(err) = self.load_error.as_ref() {
            root = root
                .child(Banner::new("workbench-load-error", err.clone()).tone(SemanticTone::Danger));
        }

        root = root
            .child(
                div().flex_1().min_h(px(280.0)).w_full().child(
                    CodeEditor::new("verve-workbench-editor", &self.editor_state)
                        .readonly(readonly)
                        .aria_label(editor_label)
                        .min_h(px(280.0)),
                ),
            )
            .child(self.render_output_panel(cx));

        root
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
        assert_eq!(mapped[0].severity, EditorDiagnosticSeverity::Error);
        assert_eq!(mapped[0].source.as_deref(), Some("profile-script"));
        assert_eq!(mapped[0].message, "ReferenceError: x is not defined");

        assert_eq!(mapped[1].line, 1);
        assert_eq!(mapped[1].column, None);
        assert_eq!(mapped[1].source, None);

        assert_eq!(mapped[2].line, 1);
        assert_eq!(mapped[2].column, None);
        assert_eq!(mapped[2].source.as_deref(), Some("preflight"));
    }

    #[test]
    fn starter_templates_compile_cleanly_through_pipeline() {
        let pipeline = CompilerPipeline::new(std::sync::Arc::new(QuickJsScriptEngine));
        let ctx = CompileContext {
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
                dns: verve_core::config::DnsConfig::default(),
                external_controller: verve_core::config::ExternalControllerConfig::default(),
            },
        };

        let report = pipeline.compile_report("rules:\n  - MATCH,DIRECT\n", &ctx);
        assert!(
            report.diagnostics.is_empty(),
            "starter templates must compile without diagnostics: {:?}",
            report.diagnostics
        );
        assert!(
            report
                .logs
                .iter()
                .any(|log| log.message.contains("Applying script to demo")),
            "starter JS template must emit console.log output: {:?}",
            report.logs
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

        assert_eq!(
            OverrideWorkbenchTab::RawYaml.language(),
            EditorLanguage::Yaml
        );
        assert_eq!(
            OverrideWorkbenchTab::Script.language(),
            EditorLanguage::JavaScript
        );
        assert_eq!(
            OverrideWorkbenchTab::GlobalScript.language(),
            EditorLanguage::JavaScript
        );
        assert!(OverrideWorkbenchTab::RuntimePreview.is_readonly());
        assert!(!OverrideWorkbenchTab::Merge.is_readonly());
        assert!(OverrideWorkbenchTab::Merge.starter_template().is_some());
        assert!(OverrideWorkbenchTab::Script.starter_template().is_some());
        assert!(OverrideWorkbenchTab::RawYaml.starter_template().is_none());
    }
}
