use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use verve_config::atomic_write_bytes;
use verve_kernel::ConfigDiagnostic;

use crate::authority::{IgnoredFieldChange, ProtectedFields};
use crate::merge::parse_yaml_object_with_warnings;
use crate::normalize::NormalizeStage;
use crate::stages::{
    GlobalMergeStage, GlobalScriptStage, ProfileMergeStage, ProfileScriptStage, QuickRulesStage,
    RuntimeInjectionStage,
};
use crate::trial::top_level_changes;
use crate::{
    CommittedConfig, CompileContext, CompileDiagnostic, CompileReport, CompiledConfig,
    CompilerStage, NoopScriptEngine, SandboxLimits, ScriptEngine, StageLog, StageTrial,
};

/// Ordered, immutable configuration compilation pipeline.
///
/// The standard pipeline runs, in order: global Merge, global Script, profile Merge, profile
/// Script (the same order as Clash Verge Rev), quick rules, runtime injection, and
/// normalization.
pub struct CompilerPipeline {
    stages: Vec<Box<dyn CompilerStage>>,
}

impl Default for CompilerPipeline {
    fn default() -> Self {
        Self::new(Arc::new(NoopScriptEngine))
    }
}

/// How [`CompilerPipeline::run`] treats a failing override stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverrideFailure {
    /// Abort the compilation with the override's diagnostic.
    Abort,
    /// Restore the document to its state before the override and continue.
    Skip,
}

/// Internal outcome of running a range of stages.
struct RunState {
    doc: Value,
    logs: Vec<StageLog>,
    diagnostics: Vec<CompileDiagnostic>,
    skipped: Vec<CompileDiagnostic>,
    ignored_changes: Vec<IgnoredFieldChange>,
}

impl CompilerPipeline {
    /// Builds the standard pipeline using `script_engine` and default [`SandboxLimits`].
    pub fn new(script_engine: Arc<dyn ScriptEngine>) -> Self {
        Self::with_limits(script_engine, SandboxLimits::default())
    }

    /// Builds the standard pipeline using `script_engine` and custom [`SandboxLimits`].
    pub fn with_limits(script_engine: Arc<dyn ScriptEngine>, limits: SandboxLimits) -> Self {
        Self {
            stages: vec![
                Box::new(GlobalMergeStage),
                Box::new(GlobalScriptStage::new(Arc::clone(&script_engine), limits)),
                Box::new(ProfileMergeStage),
                Box::new(ProfileScriptStage::new(script_engine, limits)),
                Box::new(QuickRulesStage),
                Box::new(RuntimeInjectionStage),
                Box::new(NormalizeStage),
            ],
        }
    }

    /// Builds a pipeline from an explicit sequence of [`CompilerStage`] implementations.
    pub fn with_stages(stages: Vec<Box<dyn CompilerStage>>) -> Self {
        Self { stages }
    }

    /// Names of the configured stages, in execution order.
    pub fn stage_names(&self) -> Vec<&'static str> {
        self.stages.iter().map(|stage| stage.name()).collect()
    }

    /// Compiles `raw_profile_yaml` with `ctx` purely in memory into final YAML.
    ///
    /// This is the strict variant: the first failing stage, including an override, aborts
    /// the compilation. Use [`Self::compile_report`] to skip failing overrides instead.
    pub fn compile_to_yaml(
        &self,
        raw_profile_yaml: &str,
        ctx: &CompileContext,
    ) -> Result<CompiledConfig, CompileDiagnostic> {
        let state = self.run(raw_profile_yaml, ctx, OverrideFailure::Abort, None)?;
        if let Some(diag) = state.diagnostics.into_iter().next() {
            return Err(diag);
        }
        let yaml = render_yaml(&state.doc)?;
        Ok(CompiledConfig {
            yaml,
            document: state.doc,
            logs: state.logs,
        })
    }

    /// Runs all pipeline stages in memory, returning rendered YAML plus all collected
    /// diagnostics and stage/script console logs.
    ///
    /// An override stage (Merge / Script) that fails is skipped: the document is restored to
    /// its state before that override, the diagnostic is recorded in
    /// [`CompileReport::skipped`] and as an error log, and the remaining stages still run.
    /// Any other failing stage is fatal and leaves [`CompileReport::yaml`] empty.
    pub fn compile_report(&self, raw_profile_yaml: &str, ctx: &CompileContext) -> CompileReport {
        let state = match self.run(raw_profile_yaml, ctx, OverrideFailure::Skip, None) {
            Ok(state) => state,
            Err(diag) => {
                return CompileReport {
                    diagnostics: vec![diag],
                    ..CompileReport::default()
                };
            }
        };
        let RunState {
            doc,
            logs,
            mut diagnostics,
            skipped,
            ignored_changes,
        } = state;

        let yaml = if diagnostics.is_empty() {
            match render_yaml(&doc) {
                Ok(yaml) => Some(yaml),
                Err(diag) => {
                    diagnostics.push(diag);
                    None
                }
            }
        } else {
            None
        };

        CompileReport {
            yaml,
            diagnostics,
            skipped,
            logs,
            ignored_changes,
        }
    }

    /// Trial-runs the stage named `stage_name` (for example `profile-script`) against the
    /// configuration as it stands just before that stage, and summarizes its changes per
    /// top-level key. Earlier failing overrides are skipped as in [`Self::compile_report`].
    ///
    /// Returns an error if the profile cannot be parsed, an earlier non-override stage fails,
    /// or no stage named `stage_name` exists.
    pub fn trial_stage(
        &self,
        raw_profile_yaml: &str,
        ctx: &CompileContext,
        stage_name: &str,
    ) -> Result<StageTrial, CompileDiagnostic> {
        let Some(index) = self.stages.iter().position(|s| s.name() == stage_name) else {
            return Err(CompileDiagnostic {
                stage: "trial".into(),
                line: None,
                column: None,
                message: format!("unknown compiler stage `{stage_name}`"),
            });
        };
        let state = self.run(raw_profile_yaml, ctx, OverrideFailure::Skip, Some(index))?;
        if let Some(diag) = state.diagnostics.into_iter().next() {
            return Err(diag);
        }

        let stage = &self.stages[index];
        let protected = ProtectedFields::for_runtime(&ctx.runtime);
        let before_protected = protected.read(&state.doc);
        let mut doc = state.doc.clone();
        let mut logs = Vec::new();
        let mut trial = StageTrial {
            stage: stage.name().to_owned(),
            skipped_before: state.skipped,
            ..StageTrial::default()
        };

        match stage.apply_with_logs(ctx, &mut doc, &mut logs) {
            Ok(()) => {
                if stage.is_override() {
                    let ignored = protected.ignored_changes(
                        stage.name(),
                        override_source_for_stage(ctx, stage.name()),
                        &before_protected,
                        &doc,
                    );
                    logs.extend(ignored_change_logs(&ignored));
                    trial.ignored_changes = ignored;
                }
                if let (Some(before), Some(after)) = (state.doc.as_object(), doc.as_object()) {
                    trial.changes = top_level_changes(before, after, &trial.ignored_changes);
                }
            }
            Err(mut diag) => {
                if diag.stage.is_empty() {
                    diag.stage = stage.name().to_owned();
                }
                trial.error = Some(diag);
            }
        }
        trial.logs = logs;
        Ok(trial)
    }

    /// Parses `raw_profile_yaml` and runs stages `[0, stop_before)` (all stages when `None`).
    ///
    /// Returns `Err` only when the profile cannot be parsed; stage failures are collected in
    /// [`RunState::diagnostics`] / [`RunState::skipped`]. In [`OverrideFailure::Abort`] mode the
    /// run stops at the first failing stage.
    fn run(
        &self,
        raw_profile_yaml: &str,
        ctx: &CompileContext,
        on_override_failure: OverrideFailure,
        stop_before: Option<usize>,
    ) -> Result<RunState, CompileDiagnostic> {
        let parsed = parse_yaml_object_with_warnings(raw_profile_yaml, "parse", false)?
            .ok_or_else(|| CompileDiagnostic {
                stage: "parse".into(),
                line: None,
                column: None,
                message: "profile YAML must not be empty".into(),
            })?;
        let mut root_map = parsed.map;
        let mut logs: Vec<_> = parsed
            .warnings
            .into_iter()
            .map(|msg| StageLog::warning("parse", msg))
            .collect();
        ctx.inbound_policy.filter(&mut root_map, &mut logs);

        let protected = ProtectedFields::for_runtime(&ctx.runtime);
        let mut state = RunState {
            doc: Value::Object(root_map),
            logs,
            diagnostics: Vec::new(),
            skipped: Vec::new(),
            ignored_changes: Vec::new(),
        };

        let end = stop_before.unwrap_or(self.stages.len());
        for stage in &self.stages[..end] {
            if !stage.is_override() {
                if let Err(diag) = stage.apply_with_logs(ctx, &mut state.doc, &mut state.logs) {
                    state.diagnostics.push(diag);
                    if on_override_failure == OverrideFailure::Abort {
                        break;
                    }
                }
                continue;
            }

            let snapshot = (on_override_failure == OverrideFailure::Skip
                && stage.needs_rollback_snapshot(ctx))
            .then(|| state.doc.clone());
            let before = protected.read(&state.doc);
            match stage.apply_with_logs(ctx, &mut state.doc, &mut state.logs) {
                Ok(()) => {
                    let ignored = protected.ignored_changes(
                        stage.name(),
                        override_source_for_stage(ctx, stage.name()),
                        &before,
                        &state.doc,
                    );
                    state.logs.extend(ignored_change_logs(&ignored));
                    state.ignored_changes.extend(ignored);
                }
                Err(mut diag) => {
                    if diag.stage.is_empty() {
                        diag.stage = stage.name().to_owned();
                    }
                    if on_override_failure == OverrideFailure::Abort {
                        state.diagnostics.push(diag);
                        break;
                    }
                    if let Some(snapshot) = snapshot {
                        state.doc = snapshot;
                    }
                    state.logs.push(StageLog::error(
                        stage.name(),
                        format!("override skipped: {}", diag.message),
                    ));
                    state.skipped.push(diag);
                }
            }
        }

        Ok(state)
    }

    /// Writes `yaml` to a synced candidate file inside `runtime_dir`, executes `preflight`,
    /// and atomically commits `active.yaml` (backing up any prior `active.yaml` to
    /// `last_known_good.yaml`) or rolls back cleanly on failure.
    pub async fn commit_yaml<F, Fut>(
        yaml: String,
        logs: Vec<StageLog>,
        runtime_dir: &Path,
        preflight: F,
    ) -> Result<CommittedConfig, CompileDiagnostic>
    where
        F: FnOnce(&Path) -> Fut,
        Fut: Future<Output = Result<(), Vec<ConfigDiagnostic>>>,
    {
        let runtime_dir_owned = runtime_dir.to_path_buf();
        let (temp_path, yaml) = run_blocking_io("preflight", move || {
            std::fs::create_dir_all(&runtime_dir_owned).map_err(|err| CompileDiagnostic {
                stage: "preflight".into(),
                line: None,
                column: None,
                message: format!("failed to prepare runtime directory: {err}"),
            })?;

            let mut candidate =
                tempfile::NamedTempFile::new_in(&runtime_dir_owned).map_err(|err| {
                    CompileDiagnostic {
                        stage: "preflight".into(),
                        line: None,
                        column: None,
                        message: format!("failed to create candidate runtime file: {err}"),
                    }
                })?;
            candidate
                .write_all(yaml.as_bytes())
                .map_err(|err| CompileDiagnostic {
                    stage: "preflight".into(),
                    line: None,
                    column: None,
                    message: format!("failed to write candidate runtime file: {err}"),
                })?;
            candidate
                .as_file()
                .sync_all()
                .map_err(|err| CompileDiagnostic {
                    stage: "preflight".into(),
                    line: None,
                    column: None,
                    message: format!("failed to flush candidate runtime file: {err}"),
                })?;

            // Close the file handle before passing the path to an external preflight checker
            // (important on Windows), while preserving RAII auto-cleanup on Drop.
            Ok((candidate.into_temp_path(), yaml))
        })
        .await?;

        if let Err(diags) = preflight(&temp_path).await {
            let _ = run_blocking_io("preflight", move || {
                drop(temp_path);
                Ok(())
            })
            .await;
            return Err(preflight_diagnostics_to_compile_diag(diags));
        }

        let runtime_dir_commit = runtime_dir.to_path_buf();
        let (active_path, backup_path) = run_blocking_io("commit", move || {
            let active_path = runtime_dir_commit.join("active.yaml");
            let backup_path = runtime_dir_commit.join("last_known_good.yaml");

            let backed_up = if active_path.exists() {
                let existing = std::fs::read(&active_path).map_err(|err| CompileDiagnostic {
                    stage: "commit".into(),
                    line: None,
                    column: None,
                    message: format!("failed to read previous active.yaml for backup: {err}"),
                })?;
                atomic_write_bytes(&backup_path, &existing).map_err(|err| CompileDiagnostic {
                    stage: "commit".into(),
                    line: None,
                    column: None,
                    message: format!("failed to write last_known_good.yaml: {err}"),
                })?;
                true
            } else {
                false
            };

            temp_path
                .persist(&active_path)
                .map_err(|err| CompileDiagnostic {
                    stage: "commit".into(),
                    line: None,
                    column: None,
                    message: format!("failed to atomically activate active.yaml: {}", err.error),
                })?;

            Ok((active_path, backed_up.then_some(backup_path)))
        })
        .await?;

        Ok(CommittedConfig {
            active_path,
            backup_path,
            yaml,
            logs,
        })
    }

    /// Atomically restores `last_known_good.yaml` back over `active.yaml` inside `runtime_dir`.
    ///
    /// Returns the restored `active.yaml` path on success, or a [`CompileDiagnostic`] if no
    /// backup exists or restoration fails.
    pub async fn restore_last_known_good(runtime_dir: &Path) -> Result<PathBuf, CompileDiagnostic> {
        let runtime_dir_owned = runtime_dir.to_path_buf();
        run_blocking_io("rollback", move || {
            let backup_path = runtime_dir_owned.join("last_known_good.yaml");
            let active_path = runtime_dir_owned.join("active.yaml");
            let bytes = std::fs::read(&backup_path).map_err(|err| CompileDiagnostic {
                stage: "rollback".into(),
                line: None,
                column: None,
                message: format!("failed to read last_known_good.yaml for rollback: {err}"),
            })?;
            atomic_write_bytes(&active_path, &bytes).map_err(|err| CompileDiagnostic {
                stage: "rollback".into(),
                line: None,
                column: None,
                message: format!("failed to restore active.yaml from last_known_good.yaml: {err}"),
            })?;
            Ok(active_path)
        })
        .await
    }

    /// Compiles `raw_profile_yaml`, writes a synced candidate file inside `runtime_dir`,
    /// executes `preflight`, and atomically commits `active.yaml` (backing up any prior
    /// `active.yaml` to `last_known_good.yaml`) or rolls back cleanly on failure.
    pub async fn compile_and_commit<F, Fut>(
        &self,
        raw_profile_yaml: &str,
        ctx: &CompileContext,
        runtime_dir: &Path,
        preflight: F,
    ) -> Result<CommittedConfig, CompileDiagnostic>
    where
        F: FnOnce(&Path) -> Fut,
        Fut: Future<Output = Result<(), Vec<ConfigDiagnostic>>>,
    {
        let compiled = self.compile_to_yaml(raw_profile_yaml, ctx)?;
        Self::commit_yaml(compiled.yaml, compiled.logs, runtime_dir, preflight).await
    }
}

async fn run_blocking_io<F, R>(stage: &'static str, f: F) -> Result<R, CompileDiagnostic>
where
    F: FnOnce() -> Result<R, CompileDiagnostic> + Send + 'static,
    R: Send + 'static,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::task::spawn_blocking(f)
            .await
            .map_err(|err| CompileDiagnostic {
                stage: stage.into(),
                line: None,
                column: None,
                message: format!("blocking runtime I/O worker failed: {err}"),
            })?
    } else {
        f()
    }
}

fn preflight_diagnostics_to_compile_diag(diags: Vec<ConfigDiagnostic>) -> CompileDiagnostic {
    if diags.is_empty() {
        return CompileDiagnostic {
            stage: "preflight".into(),
            line: None,
            column: None,
            message: "kernel preflight validation failed".into(),
        };
    }

    let first_line = diags[0].line;
    let first_column = diags[0].column;
    let message = diags
        .into_iter()
        .map(|diag| diag.message)
        .collect::<Vec<_>>()
        .join("; ");

    CompileDiagnostic {
        stage: "preflight".into(),
        line: first_line,
        column: first_column,
        message,
    }
}

fn render_yaml(doc: &Value) -> Result<String, CompileDiagnostic> {
    serde_yaml_ng::to_string(doc).map_err(|err| CompileDiagnostic {
        stage: "serialize".into(),
        line: None,
        column: None,
        message: format!("failed to render compiled YAML: {err}"),
    })
}

fn override_source_for_stage<'a>(ctx: &'a CompileContext, stage: &str) -> Option<&'a str> {
    match stage {
        "global-merge" => ctx.global_merge_yaml.as_deref(),
        "global-script" => ctx.global_script.as_deref(),
        "profile-merge" => ctx.profile_merge_yaml.as_deref(),
        "profile-script" => ctx.profile_script.as_deref(),
        _ => None,
    }
}

fn ignored_change_logs(ignored: &[IgnoredFieldChange]) -> Vec<StageLog> {
    ignored
        .iter()
        .map(|entry| {
            StageLog::warning(
                &entry.stage,
                format!(
                    "ignored change to `{}`: controlled by app settings",
                    entry.path
                ),
            )
        })
        .collect()
}
