//! Exchange plain override drafts without evaluating or applying them.
use super::super::local_file::local;
use super::{
    ConfirmDialogSpec, OverrideWorkbenchSheet, OverrideWorkbenchTab as Tab, clear_diagnostics,
};
use gpui::{Context, PathPromptOptions, Window};
use rust_i18n::t;
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};

const MAX_BYTES: usize = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum Failure {
    Access,
    Script,
    Merge,
    Size,
    Exists,
    Managed,
}

impl Failure {
    fn message(self) -> String {
        match self {
            Self::Access => t!("plugin_files.failed"),
            Self::Script => t!("plugin_files.js"),
            Self::Merge => t!("plugin_files.yaml"),
            Self::Size => t!("plugin_files.size"),
            Self::Exists => t!("plugin_files.exists"),
            Self::Managed => t!("plugin_files.managed"),
        }
        .into_owned()
    }
}

fn check_path(path: &Path, tab: Tab) -> Result<(), Failure> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if !local(path)
        || path
            .file_name()
            .is_none_or(|v| v.to_string_lossy().contains(':'))
    {
        return Err(Failure::Access);
    }
    match tab {
        Tab::Script | Tab::GlobalScript if ext.eq_ignore_ascii_case("js") => Ok(()),
        Tab::Merge | Tab::GlobalMerge
            if ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml") =>
        {
            Ok(())
        }
        Tab::Script | Tab::GlobalScript => Err(Failure::Script),
        Tab::Merge | Tab::GlobalMerge => Err(Failure::Merge),
        _ => Err(Failure::Access),
    }
}

fn read(path: &Path, tab: Tab) -> Result<String, Failure> {
    check_path(path, tab)?;
    let path = path.canonicalize().map_err(|_| Failure::Access)?;
    check_path(&path, tab)?;
    if !path.is_file() {
        return Err(Failure::Access);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes))
        .map_err(|_| Failure::Access)?;
    if bytes.len() > MAX_BYTES {
        return Err(Failure::Size);
    }
    let error = match tab {
        Tab::Script | Tab::GlobalScript => Failure::Script,
        _ => Failure::Merge,
    };
    let text = std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
        .ok()
        .filter(|s| !s.contains('\0') && !s.trim().is_empty())
        .ok_or(error)?;
    Ok(text.to_owned())
}

fn write(mut path: PathBuf, tab: Tab, contents: &str, root: &Path) -> Result<(), Failure> {
    if contents.len() > MAX_BYTES {
        return Err(Failure::Size);
    }
    if path.extension().is_none() {
        path.set_extension(if matches!(tab, Tab::Script | Tab::GlobalScript) {
            "js"
        } else {
            "yaml"
        });
    }
    check_path(&path, tab)?;
    let parent = path
        .parent()
        .ok_or(Failure::Access)?
        .canonicalize()
        .map_err(|_| Failure::Access)?;
    let root = root.canonicalize().map_err(|_| Failure::Access)?;
    if parent.starts_with(root) {
        return Err(Failure::Managed);
    }
    let path = parent.join(path.file_name().ok_or(Failure::Access)?);
    check_path(&path, tab)?;
    let mut file = File::create_new(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            Failure::Exists
        } else {
            Failure::Access
        }
    })?;
    if file
        .write_all(contents.as_bytes())
        .and_then(|_| file.sync_all())
        .is_err()
    {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(Failure::Access);
    }
    Ok(())
}

impl OverrideWorkbenchSheet {
    pub(super) fn import_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.loading || !self.active_tab.supports_trial() {
            return;
        }
        let tab = self.active_tab;
        let generation = self.load_generation;
        let before = self.editor_text(cx);
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let weak = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                let result = match picker.await {
                    Ok(Ok(Some(paths))) if paths.len() == 1 => {
                        cx.background_executor()
                            .spawn(async move { read(&paths[0], tab) })
                            .await
                    }
                    Ok(Ok(_)) => return,
                    _ => Err(Failure::Access),
                };
                let _ = cx.update(|window, cx| {
                    weak.update(cx, |this, cx| {
                        let text = match result {
                            Ok(text) => text,
                            Err(err) => {
                                this.commands.notify_error(err.message());
                                return;
                            }
                        };
                        if !this.same_draft(generation, &before, cx) || before == text {
                            return;
                        }
                        if this.is_dirty(cx) {
                            let Some(shell) = this.shell.clone() else {
                                return;
                            };
                            let weak = cx.weak_entity();
                            shell.open_confirm(
                                ConfirmDialogSpec::new(
                                    t!("common.unsaved_changes.title").into_owned(),
                                    t!("plugin_files.replace").into_owned(),
                                    t!("profiles.workbench.template_replace_btn").into_owned(),
                                    move |window, cx| {
                                        let _ = weak.update(cx, |sheet, cx| {
                                            if sheet.same_draft(generation, &before, cx) {
                                                sheet.import_text(text.clone(), window, cx);
                                            }
                                        });
                                    },
                                )
                                .destructive(true),
                                window,
                                cx,
                            );
                        } else {
                            this.import_text(text, window, cx);
                        }
                    })
                });
            })
            .detach();
    }

    fn same_draft(&self, generation: u64, before: &str, cx: &Context<Self>) -> bool {
        if self.busy
            || self.loading
            || self.load_generation != generation
            || self.editor_text(cx) != before
        {
            self.commands
                .notify_error(t!("plugin_files.changed").into_owned());
            return false;
        }
        true
    }

    fn import_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.set_editor_text(text, window, cx);
        clear_diagnostics(&self.editor_state, cx);
        self.diagnostics.clear();
        self.warnings.clear();
        self.ignored_changes.clear();
        self.console_logs.clear();
        self.trial = None;
        self.load_error = None;
        self.commands
            .notify_info(t!("plugin_files.loaded").into_owned());
    }

    pub(super) fn export_file(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.loading {
            return;
        }
        let tab = self.active_tab;
        let name = match tab {
            Tab::Script | Tab::GlobalScript => "override.js",
            Tab::Merge | Tab::GlobalMerge => "merge.yaml",
            _ => return,
        };
        let Some(root) = self
            .loaded_file_path
            .as_deref()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .map(Path::to_owned)
        else {
            return;
        };
        let contents = self.editor_text(cx);
        let picker = cx.prompt_for_new_path(Path::new(""), Some(name));
        let commands = self.commands.clone();
        window
            .spawn(cx, async move |cx| {
                let result = match picker.await {
                    Ok(Ok(Some(path))) => {
                        cx.background_executor()
                            .spawn(async move { write(path, tab, &contents, &root) })
                            .await
                    }
                    Ok(Ok(None)) => return,
                    _ => Err(Failure::Access),
                };
                match result {
                    Ok(()) => commands.notify_info(t!("plugin_files.saved").into_owned()),
                    Err(error) => commands.notify_error(error.message()),
                }
            })
            .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_local_text_and_valid_extensions_only() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("input.YML");
        std::fs::write(&p, b"\xef\xbb\xbfmode: rule").unwrap();
        assert_eq!(read(&p, Tab::Merge).unwrap(), "mode: rule");
        assert_eq!(read(&p, Tab::Script), Err(Failure::Script));
        assert_eq!(read(&p, Tab::RuntimePreview), Err(Failure::Access));
        for invalid in [&b"\xff"[..], b"x\0", b"  "] {
            std::fs::write(&p, invalid).unwrap();
            assert_eq!(read(&p, Tab::GlobalMerge), Err(Failure::Merge));
        }
        File::create(&p)
            .unwrap()
            .set_len(MAX_BYTES as u64 + 1)
            .unwrap();
        assert_eq!(read(&p, Tab::GlobalMerge), Err(Failure::Size));
    }

    #[test]
    fn export_never_overwrites_or_writes_into_managed_folders() {
        let dir = tempfile::tempdir().unwrap();
        let managed = tempfile::tempdir().unwrap();
        let root = managed.path();
        let dest = dir.path().join("plugin");
        write(dest.clone(), Tab::GlobalScript, "original", root).unwrap();
        assert_eq!(
            write(dest.clone(), Tab::Script, "overwrite", root),
            Err(Failure::Exists)
        );
        assert_eq!(
            read(&dest.with_extension("js"), Tab::GlobalScript).unwrap(),
            "original"
        );
        assert_eq!(
            write(root.join("config.yaml"), Tab::Merge, "test", root),
            Err(Failure::Managed)
        );
        assert!(!root.join("config.yaml").exists());
    }
}
