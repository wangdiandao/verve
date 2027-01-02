//! Scoped right-hand side sheet for creating a new local YAML profile or importing one from disk,
//! styled with Concept C ("Editorial Sanctuary") `ModeButtonGroup` and tonal `SegmentedGroup` fields.

use std::path::PathBuf;

use gpui::{
    App, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    PathPromptOptions, Render, Styled, Subscription, Window, div, px,
};
use gpui_material::theme::{ColorRole, CornerShape};
use gpui_material::{
    Button, ButtonVariant, ControlSize, Text, TextField, TextFieldColorOverrides, TextFieldColors,
    TextFieldEvent, TextFieldState,
};
use gpui_material_symbols::Symbol;
use verve_core::{generate_profile_id, validate_profile_yaml};
use verve_editor::{CodeEditor, EditorLanguage, EditorState, InputEvent, create_editor_state};
use verve_ui_kit::{
    ModeButtonGroup, ModeOption, MorphLoader, SegmentedGroup, SegmentedRow, SheetBody, SheetFooter,
    ThemeTokens, theme_tokens,
};

use crate::bridge::{CommandDispatcher, ToastAction, UiStore};
use crate::shell::nav::{symbol_icon, symbol_icon_filled};
use crate::shell::sheet_host::ShellHandle;

/// Maximum local YAML file size allowed when importing from disk (`16 MiB`).
pub const MAX_IMPORT_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Minimal valid Mihomo YAML starter template pre-filled when creating a new local profile.
pub const DEFAULT_LOCAL_YAML_TEMPLATE: &str = "\
mixed-port: 7897
allow-lan: false
mode: rule
log-level: info
proxies: []
proxy-groups:
  - name: Proxy
    type: select
    proxies:
      - DIRECT
rules:
  - MATCH,DIRECT
";

/// Active workflow tab inside [`NewLocalProfileSheet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LocalImportMode {
    /// Author a new YAML profile directly in the sheet.
    #[default]
    CreateNew,
    /// Import an existing `.yaml` / `.yml` file from local disk.
    ImportFile,
}

enum FileImportError {
    TooLarge,
    Io(String),
    InvalidYaml(String),
}

fn read_and_validate_yaml_file(path: &std::path::Path) -> Result<String, FileImportError> {
    let meta = std::fs::metadata(path).map_err(|err| FileImportError::Io(err.to_string()))?;
    if meta.len() > MAX_IMPORT_FILE_BYTES {
        return Err(FileImportError::TooLarge);
    }
    let content =
        std::fs::read_to_string(path).map_err(|err| FileImportError::Io(err.to_string()))?;
    if let Err(err) = validate_profile_yaml(&content) {
        return Err(FileImportError::InvalidYaml(err.to_string()));
    }
    Ok(content)
}

fn tonal_field_colors(tokens: &ThemeTokens) -> TextFieldColors {
    TextFieldColors {
        unfocused: TextFieldColorOverrides {
            container: Some(tokens.surface_container_high),
            indicator: Some(gpui::transparent_black()),
            ..Default::default()
        },
        focused: TextFieldColorOverrides {
            container: Some(tokens.surface_container_highest),
            indicator: Some(gpui::transparent_black()),
            ..Default::default()
        },
        invalid: TextFieldColorOverrides {
            container: Some(tokens.error_container),
            indicator: Some(gpui::transparent_black()),
            ..Default::default()
        },
        disabled: TextFieldColorOverrides {
            container: Some(tokens.surface_container),
            indicator: Some(gpui::transparent_black()),
            ..Default::default()
        },
        hovered_indicator: Some(gpui::transparent_black()),
    }
}

/// Scoped side-sheet view handling both "Create New YAML" and "Import Local File" workflows.
pub struct NewLocalProfileSheet {
    store: Entity<UiStore>,
    commands: CommandDispatcher,
    shell: ShellHandle,
    mode: LocalImportMode,
    name_input: Entity<TextFieldState>,
    yaml_editor: Entity<EditorState>,
    file_path_input: Entity<TextFieldState>,
    importing: bool,
    error_message: Option<String>,
    _subs: Vec<Subscription>,
}

impl NewLocalProfileSheet {
    /// Creates a fresh [`NewLocalProfileSheet`] with pre-filled starter YAML and local editor states.
    pub fn new(
        store: Entity<UiStore>,
        commands: CommandDispatcher,
        shell: ShellHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_placeholder = rust_i18n::t!("profiles.local_sheet.name_placeholder").into_owned();
        let path_placeholder =
            rust_i18n::t!("profiles.local_sheet.file_path_placeholder").into_owned();

        let name_input = cx.new(|cx| TextFieldState::new(window, cx).placeholder(name_placeholder));
        let yaml_editor = create_editor_state(
            EditorLanguage::Yaml,
            DEFAULT_LOCAL_YAML_TEMPLATE,
            false,
            window,
            cx,
        );
        let file_path_input =
            cx.new(|cx| TextFieldState::new(window, cx).placeholder(path_placeholder));

        let name_sub = cx.subscribe(&name_input, |this, _, ev: &TextFieldEvent, cx| {
            if matches!(ev, TextFieldEvent::Change) && this.error_message.take().is_some() {
                cx.notify();
            }
        });
        let yaml_sub = cx.subscribe(&yaml_editor, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) && this.error_message.take().is_some() {
                cx.notify();
            }
        });
        let path_sub = cx.subscribe_in(
            &file_path_input,
            window,
            |this, _, ev: &TextFieldEvent, window, cx| match ev {
                TextFieldEvent::Change => {
                    if this.error_message.take().is_some() {
                        cx.notify();
                    }
                }
                TextFieldEvent::PressEnter { .. } if this.mode == LocalImportMode::ImportFile => {
                    this.submit_import_file(window, cx);
                }
                _ => {}
            },
        );

        Self {
            store,
            commands,
            shell,
            mode: LocalImportMode::CreateNew,
            name_input,
            yaml_editor,
            file_path_input,
            importing: false,
            error_message: None,
            _subs: vec![name_sub, yaml_sub, path_sub],
        }
    }

    /// Returns the currently selected [`LocalImportMode`].
    pub const fn mode(&self) -> LocalImportMode {
        self.mode
    }

    /// Switches between [`LocalImportMode::CreateNew`] and [`LocalImportMode::ImportFile`].
    pub fn set_mode(&mut self, mode: LocalImportMode, cx: &mut Context<Self>) {
        if !self.importing && self.mode != mode {
            self.mode = mode;
            self.error_message = None;
            cx.notify();
        }
    }

    /// Returns `true` while reading, validating or registering the profile.
    pub const fn is_importing(&self) -> bool {
        self.importing
    }

    /// Returns the current inline validation/IO error message, if any.
    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    /// Returns `true` when the user has entered unsaved profile details or modified the template.
    pub fn is_dirty(&self, cx: &App) -> bool {
        !self.name_input.read(cx).value().trim().is_empty()
            || !self.file_path_input.read(cx).value().trim().is_empty()
            || self.yaml_editor.read(cx).value().as_ref() != DEFAULT_LOCAL_YAML_TEMPLATE
    }

    /// Sets the profile name input text programmatically.
    pub fn set_name(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = name.to_owned();
        self.name_input.update(cx, |state, cx| {
            state.set_value(value, window, cx);
        });
        self.error_message = None;
        cx.notify();
    }

    /// Sets the YAML editor text programmatically.
    pub fn set_yaml(&mut self, yaml: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = yaml.to_owned();
        self.yaml_editor.update(cx, |state, cx| {
            state.set_value(value, window, cx);
        });
        self.error_message = None;
        cx.notify();
    }

    /// Sets the local file path input text programmatically.
    pub fn set_file_path(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = path.to_owned();
        self.file_path_input.update(cx, |state, cx| {
            state.set_value(value, window, cx);
        });
        self.error_message = None;
        cx.notify();
    }

    /// Validates and submits the active mode (`CreateNew` or `ImportFile`).
    ///
    /// Returns `true` when client-side validation passed and import was dispatched.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.importing {
            return false;
        }
        match self.mode {
            LocalImportMode::CreateNew => self.submit_create_new(window, cx),
            LocalImportMode::ImportFile => self.submit_import_file(window, cx),
        }
    }

    fn browse_local_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let Ok(result) = receiver.await else {
                    return;
                };
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| match result {
                        Ok(Some(paths)) => {
                            if let Some(path) = paths.into_iter().next() {
                                let path_str = path.to_string_lossy().into_owned();
                                this.file_path_input.update(cx, |state, cx| {
                                    state.set_value(path_str, window, cx);
                                });
                                let name_empty = this.name_input.read(cx).value().trim().is_empty();
                                if name_empty
                                    && let Some(stem) = path
                                        .file_stem()
                                        .and_then(|s| s.to_str())
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                {
                                    let stem = stem.to_owned();
                                    this.name_input.update(cx, |state, cx| {
                                        state.set_value(stem, window, cx);
                                    });
                                }
                                this.error_message = None;
                                cx.notify();
                            }
                        }
                        Ok(None) => {}
                        Err(err) => {
                            this.error_message = Some(
                                rust_i18n::t!(
                                    "profiles.local_sheet.error_picker",
                                    error = err.to_string()
                                )
                                .into_owned(),
                            );
                            cx.notify();
                        }
                    });
                });
            })
            .detach();
    }

    fn submit_create_new(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let name = self.name_input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.error_message =
                Some(rust_i18n::t!("profiles.local_sheet.error_empty_name").into_owned());
            cx.notify();
            return false;
        }

        let raw_yaml = self.yaml_editor.read(cx).value().to_string();
        if let Err(err) = validate_profile_yaml(&raw_yaml) {
            self.error_message = Some(
                rust_i18n::t!(
                    "profiles.local_sheet.error_invalid_yaml",
                    error = err.to_string()
                )
                .into_owned(),
            );
            cx.notify();
            return false;
        }

        self.register_profile(name, raw_yaml, window, cx);
        true
    }

    fn register_profile(
        &mut self,
        name: String,
        yaml: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_unique_id(&name, cx);
        let mode = self.mode;
        let bus = self.commands.bus().clone();
        let weak = cx.weak_entity();
        self.importing = true;
        self.error_message = None;
        cx.notify();
        let task = self
            .commands
            .tokio_handle()
            .spawn(async move { bus.import_local_profile(id, name, yaml, None).await });
        window
            .spawn(cx, async move |cx| {
                let result = task
                    .await
                    .unwrap_or(Err(verve_core::CoreError::ChannelClosed));
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.importing = false;
                        cx.notify();
                        let entry = match result {
                            Ok(entry) => entry,
                            Err(error) => {
                                this.error_message = Some(crate::i18n::localize_core_error(&error));
                                return;
                            }
                        };
                        this.store
                            .update(cx, |store, cx| store.sync_from_snapshot(cx));
                        let active = this.store.read(cx).profiles().active_profile_id.is_some();
                        let label = match (mode, active) {
                            (LocalImportMode::CreateNew, true) => {
                                "profiles.local_sheet.created_toast"
                            }
                            (LocalImportMode::ImportFile, true) => {
                                "profiles.local_sheet.imported_toast"
                            }
                            (LocalImportMode::CreateNew, false) => {
                                "profiles.local_sheet.created_and_activated_toast"
                            }
                            (LocalImportMode::ImportFile, false) => {
                                "profiles.local_sheet.imported_and_activated_toast"
                            }
                        };
                        let message = rust_i18n::t!(label, name = entry.name.as_str()).into_owned();
                        if active {
                            this.commands.notify_info_with_action(
                                message,
                                ToastAction::ActivateProfile(entry.id.clone()),
                            );
                        } else {
                            this.commands
                                .activate_first_profile(entry.id.clone(), message);
                        }
                        this.shell.close_sheet(window, cx);
                        this.shell.navigate_to_profile(entry.id, window, cx);
                    });
                });
            })
            .detach();
    }

    fn submit_import_file(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let raw_path = self.file_path_input.read(cx).value().trim().to_owned();
        if raw_path.is_empty() {
            self.error_message =
                Some(rust_i18n::t!("profiles.local_sheet.error_empty_path").into_owned());
            cx.notify();
            return false;
        }

        let path = PathBuf::from(&raw_path);
        let entered_name = self.name_input.read(cx).value().trim().to_owned();
        let name = if !entered_name.is_empty() {
            entered_name
        } else {
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::trim)
                .filter(|stem| !stem.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| rust_i18n::t!("profiles.local_sheet.default_name").into_owned())
        };

        self.importing = true;
        self.error_message = None;
        cx.notify();

        let weak = cx.weak_entity();
        let bg = cx.background_executor().clone();
        window
            .spawn(cx, async move |cx| {
                let read_result = bg
                    .spawn(async move { read_and_validate_yaml_file(&path) })
                    .await;
                let _ = cx.update(|window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.importing = false;
                        match read_result {
                            Ok(content) => {
                                this.register_profile(name, content, window, cx);
                            }
                            Err(FileImportError::TooLarge) => {
                                this.error_message = Some(
                                    rust_i18n::t!(
                                        "profiles.local_sheet.error_file_too_large",
                                        max_mb = MAX_IMPORT_FILE_BYTES / (1024 * 1024)
                                    )
                                    .into_owned(),
                                );
                            }
                            Err(FileImportError::Io(err)) => {
                                this.error_message = Some(
                                    rust_i18n::t!(
                                        "profiles.local_sheet.error_read_file",
                                        error = err
                                    )
                                    .into_owned(),
                                );
                            }
                            Err(FileImportError::InvalidYaml(err)) => {
                                this.error_message = Some(
                                    rust_i18n::t!(
                                        "profiles.local_sheet.error_invalid_yaml",
                                        error = err
                                    )
                                    .into_owned(),
                                );
                            }
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
        true
    }

    fn next_unique_id(&self, name: &str, cx: &Context<Self>) -> String {
        let profiles = self.store.read(cx).profiles();
        let existing_ids: Vec<&str> = profiles.profiles.iter().map(|p| p.id.as_str()).collect();
        generate_profile_id(name, &existing_ids)
    }
}

impl Render for NewLocalProfileSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let field_colors = tonal_field_colors(&tokens);
        let selected_mode = match self.mode {
            LocalImportMode::CreateNew => "create",
            LocalImportMode::ImportFile => "file",
        };

        let short = window.viewport_size().height < px(600.0);
        let weak_mode = cx.weak_entity();
        let mode_switcher = ModeButtonGroup::new(
            "local-profile-mode-group",
            rust_i18n::t!("profiles.local_sheet.mode_label").into_owned(),
            [
                ModeOption::new(
                    "create",
                    rust_i18n::t!("profiles.local_sheet.mode_create").into_owned(),
                )
                .disabled(self.importing)
                .icon(|| symbol_icon(Symbol::EDIT_NOTE)),
                ModeOption::new(
                    "file",
                    rust_i18n::t!("profiles.local_sheet.mode_file").into_owned(),
                )
                .disabled(self.importing)
                .icon(|| symbol_icon(Symbol::UPLOAD_FILE)),
            ],
        )
        .selected(selected_mode)
        .size(ControlSize::Small)
        .on_change(move |selected, _, cx| {
            let next = match selected.as_ref() {
                "file" => LocalImportMode::ImportFile,
                _ => LocalImportMode::CreateNew,
            };
            let _ = weak_mode.update(cx, |this, cx| {
                this.set_mode(next, cx);
            });
        });

        let mut body = SheetBody::new().child(mode_switcher);

        if let Some(err) = self.error_message.as_ref() {
            body = body.child(
                div()
                    .id("local-profile-error")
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

        let mut name_field = TextField::filled(
            "local-profile-name",
            rust_i18n::t!("profiles.local_sheet.name_label").into_owned(),
            &self.name_input,
        )
        .show_label(false)
        .shape(CornerShape::Radii([14.0; 4]))
        .indicator_width(px(0.0), px(0.0))
        .min_height(px(42.0))
        .colors(field_colors)
        .disabled(self.importing)
        .clearable(true);

        if self.mode == LocalImportMode::CreateNew {
            name_field = name_field.required(true);
        }

        let name_row = SegmentedRow::new()
            .padding_x(px(16.0))
            .padding_y(px(if short { 6.0 } else { 12.0 }))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        Text::label_medium(
                            rust_i18n::t!("profiles.local_sheet.name_label").into_owned(),
                        )
                        .emphasized(true)
                        .color(ColorRole::OnSurfaceVariant),
                    )
                    .child(name_field),
            );

        let second_row = match self.mode {
            LocalImportMode::CreateNew => {
                // Reserve space for the title, source switcher, name field and actions.
                let editor_height =
                    (window.viewport_size().height - px(488.0)).clamp(px(72.0), px(260.0));
                let yaml_label = rust_i18n::t!("profiles.local_sheet.yaml_label").into_owned();
                SegmentedRow::new()
                    .padding_x(px(16.0))
                    .padding_y(px(if short { 6.0 } else { 14.0 }))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                Text::label_medium(yaml_label.clone())
                                    .emphasized(true)
                                    .color(ColorRole::OnSurfaceVariant),
                            )
                            .child(
                                div().w_full().rounded(px(16.0)).overflow_hidden().child(
                                    CodeEditor::new("local-profile-yaml", &self.yaml_editor)
                                        .aria_label(yaml_label)
                                        .disabled(self.importing)
                                        .h(editor_height),
                                ),
                            ),
                    )
            }
            LocalImportMode::ImportFile => {
                let weak_browse = cx.weak_entity();
                let path_field = TextField::filled(
                    "local-profile-path",
                    rust_i18n::t!("profiles.local_sheet.file_path_label").into_owned(),
                    &self.file_path_input,
                )
                .show_label(false)
                .shape(CornerShape::Radii([14.0; 4]))
                .indicator_width(px(0.0), px(0.0))
                .min_height(px(42.0))
                .colors(field_colors)
                .disabled(self.importing)
                .clearable(true)
                .required(true);

                SegmentedRow::new()
                    .padding_x(px(16.0))
                    .padding_y(px(14.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                Text::label_medium(
                                    rust_i18n::t!("profiles.local_sheet.file_path_label")
                                        .into_owned(),
                                )
                                .emphasized(true)
                                .color(ColorRole::OnSurfaceVariant),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(div().flex_1().min_w_0().child(path_field))
                                    .child(
                                        div().flex_none().child(
                                            Button::new(
                                                "local-profile-browse-btn",
                                                rust_i18n::t!("profiles.local_sheet.browse_btn")
                                                    .into_owned(),
                                            )
                                            .size(ControlSize::Small)
                                            .variant(ButtonVariant::FilledTonal)
                                            .leading_icon(symbol_icon(Symbol::FOLDER_OPEN))
                                            .disabled(self.importing)
                                            .on_activate(move |window, cx| {
                                                let _ = weak_browse.update(cx, |this, cx| {
                                                    this.browse_local_file(window, cx);
                                                });
                                            }),
                                        ),
                                    ),
                            ),
                    )
            }
        };

        body = body.child(SegmentedGroup::new().row(name_row).row(second_row));

        let cancel_shell = self.shell.clone();
        let weak_submit = cx.weak_entity();
        let (submit_label, submit_symbol) = match self.mode {
            LocalImportMode::CreateNew => {
                (rust_i18n::t!("common.create").into_owned(), Symbol::ADD)
            }
            LocalImportMode::ImportFile => (
                rust_i18n::t!("common.import").into_owned(),
                Symbol::UPLOAD_FILE,
            ),
        };

        let footer = SheetFooter::new()
            .child(
                Button::new(
                    "local-profile-cancel-btn",
                    rust_i18n::t!("common.cancel").into_owned(),
                )
                .size(ControlSize::Small)
                .variant(ButtonVariant::Text)
                .disabled(self.importing)
                .on_activate(move |window, cx| {
                    cancel_shell.request_close_sheet(window, cx);
                }),
            )
            .child(
                Button::new("local-profile-submit-btn", submit_label.clone())
                    .size(ControlSize::Small)
                    .variant(ButtonVariant::Filled)
                    .leading_icon(if self.importing {
                        MorphLoader::new("local-profile-submit-loader", submit_label)
                            .size(px(16.0))
                            .color(tokens.on_primary)
                            .into_any_element()
                    } else {
                        symbol_icon(submit_symbol).into_any_element()
                    })
                    .disabled(self.importing)
                    .on_activate(move |window, cx| {
                        let _ = weak_submit.update(cx, |this, cx| {
                            this.submit(window, cx);
                        });
                    }),
            );

        div()
            .id("new-local-profile-sheet")
            .w_full()
            .child(body.child(footer))
    }
}
