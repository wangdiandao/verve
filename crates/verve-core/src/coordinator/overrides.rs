//! Override file editing, live preview compilation, quick rules, and compiler pipeline orchestration.

use std::io::{ErrorKind, Write};
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use verve_compiler::{
    CommittedConfig, CompileContext, CompileDiagnostic, CompileReport, CompilerPipeline,
    IgnoredFieldChange, RuntimeInjectionConfig, StageTrial, TunInjectionConfig,
};
use verve_config::{ConfigManager, ProfileEntry};
use verve_kernel::{ConfigDiagnostic, ProxyKernel};

use crate::commands::{OverrideCompileReport, OverrideTarget};
use crate::coordinator::{AppCoordinator, parse_log_level, parse_proxy_mode};
use crate::error::CoreError;

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) fn handle_read_override_content(
        &self,
        target: &OverrideTarget,
    ) -> Result<String, CoreError> {
        match target {
            OverrideTarget::ActiveRuntimeYaml => {
                Ok(self.config_manager.read_active_yaml()?.unwrap_or_default())
            }
            OverrideTarget::ProfileRaw(profile_id) => {
                let profile = self.find_profile(profile_id)?;
                Ok(self.config_manager.read_profile_yaml(&profile.file_name)?)
            }
            OverrideTarget::ProfileMerge(profile_id) => {
                let profile = self.find_profile(profile_id)?;
                match profile.merge_file_name.as_deref() {
                    Some(file) => {
                        Ok(read_optional_override(&self.config_manager, file)?.unwrap_or_default())
                    }
                    None => Ok(String::new()),
                }
            }
            OverrideTarget::ProfileScript(profile_id) => {
                let profile = self.find_profile(profile_id)?;
                match profile.script_file_name.as_deref() {
                    Some(file) => {
                        Ok(read_optional_override(&self.config_manager, file)?.unwrap_or_default())
                    }
                    None => Ok(String::new()),
                }
            }
            OverrideTarget::GlobalMerge => Ok(read_optional_override(
                &self.config_manager,
                ConfigManager::GLOBAL_MERGE_FILE,
            )?
            .unwrap_or_default()),
            OverrideTarget::GlobalScript => Ok(read_optional_override(
                &self.config_manager,
                ConfigManager::GLOBAL_SCRIPT_FILE,
            )?
            .unwrap_or_default()),
        }
    }

    pub(super) fn handle_resolve_override_file_path(
        &mut self,
        target: &OverrideTarget,
    ) -> Result<PathBuf, CoreError> {
        match target {
            OverrideTarget::ActiveRuntimeYaml => Ok(self.config_manager.active_yaml_path()),
            OverrideTarget::ProfileRaw(profile_id) => {
                let profile = self.find_profile(profile_id)?;
                Ok(self.config_manager.profile_file_path(&profile.file_name)?)
            }
            OverrideTarget::ProfileMerge(profile_id) => {
                let file_name = self.ensure_profile_merge_file_name(profile_id)?;
                let path = self.config_manager.override_file_path(&file_name)?;
                ensure_file_exists(&path)?;
                Ok(path)
            }
            OverrideTarget::ProfileScript(profile_id) => {
                let file_name = self.ensure_profile_script_file_name(profile_id)?;
                let path = self.config_manager.override_file_path(&file_name)?;
                ensure_file_exists(&path)?;
                Ok(path)
            }
            OverrideTarget::GlobalMerge => {
                let path = self
                    .config_manager
                    .override_file_path(ConfigManager::GLOBAL_MERGE_FILE)?;
                ensure_file_exists(&path)?;
                Ok(path)
            }
            OverrideTarget::GlobalScript => {
                let path = self
                    .config_manager
                    .override_file_path(ConfigManager::GLOBAL_SCRIPT_FILE)?;
                ensure_file_exists(&path)?;
                Ok(path)
            }
        }
    }

    pub(super) async fn handle_save_override_content(
        &mut self,
        target: OverrideTarget,
        content: String,
    ) -> Result<OverrideCompileReport, CoreError> {
        if matches!(target, OverrideTarget::ActiveRuntimeYaml) {
            return Err(CoreError::InvalidInput(
                "active runtime YAML is read-only and cannot be saved directly".into(),
            ));
        }

        let affected_profile_id = match &target {
            OverrideTarget::ProfileRaw(profile_id) => {
                let file_name = self.find_profile(profile_id)?.file_name.clone();
                self.write_profile_draft(profile_id, &file_name, &content)
                    .await?;
                Some(profile_id.clone())
            }
            OverrideTarget::ProfileMerge(profile_id) => {
                let file_name = self.ensure_profile_merge_file_name(profile_id)?;
                self.config_manager
                    .write_override_file(&file_name, &content)?;
                Some(profile_id.clone())
            }
            OverrideTarget::ProfileScript(profile_id) => {
                let file_name = self.ensure_profile_script_file_name(profile_id)?;
                self.config_manager
                    .write_override_file(&file_name, &content)?;
                Some(profile_id.clone())
            }
            OverrideTarget::GlobalMerge => {
                self.config_manager
                    .write_override_file(ConfigManager::GLOBAL_MERGE_FILE, &content)?;
                self.syncable.active_profile_id.clone()
            }
            OverrideTarget::GlobalScript => {
                self.config_manager
                    .write_override_file(ConfigManager::GLOBAL_SCRIPT_FILE, &content)?;
                self.syncable.active_profile_id.clone()
            }
            OverrideTarget::ActiveRuntimeYaml => unreachable!("checked above"),
        };

        let Some(compile_profile_id) = affected_profile_id else {
            let (raw_yaml, ctx) = self.resolve_preview_inputs(None, Some((&target, content)))?;
            let report = self.run_compile_report_blocking(raw_yaml, ctx).await?;
            let outcome = split_report(&target, report);
            self.publish_compile_report_to_profiles(
                &outcome.diagnostics,
                &outcome.warnings,
                &outcome.logs,
                &outcome.ignored_changes,
            );
            return Ok(outcome.into_report());
        };

        let (_profile, raw_yaml, mut ctx) = self.build_compile_inputs(&compile_profile_id)?;
        let is_active =
            self.syncable.active_profile_id.as_deref() == Some(compile_profile_id.as_str());
        let affects_active_runtime = is_active
            && match &target {
                OverrideTarget::GlobalMerge => self.syncable.global_merge_enabled,
                OverrideTarget::GlobalScript => self.syncable.global_script_enabled,
                _ => true,
            };

        if matches!(target, OverrideTarget::GlobalMerge) && ctx.global_merge_yaml.is_none() {
            ctx.global_merge_yaml = Some(content);
        } else if matches!(target, OverrideTarget::GlobalScript) && ctx.global_script.is_none() {
            ctx.global_script = Some(content);
        }

        let report = self.run_compile_report_blocking(raw_yaml, ctx).await?;
        let mut outcome = split_report(&target, report);
        if !outcome.diagnostics.is_empty() {
            // The edited override itself (or the profile) failed: keep the running config.
            self.publish_compile_report_to_profiles(
                &outcome.diagnostics,
                &outcome.warnings,
                &outcome.logs,
                &outcome.ignored_changes,
            );
            if affects_active_runtime && self.supervisor.is_running() {
                let reason = outcome
                    .diagnostics
                    .first()
                    .map(|d| d.message.clone())
                    .unwrap_or_else(|| "configuration compilation failed".into());
                self.set_running_previous_revision(reason);
            }
            return Ok(outcome.into_report());
        }

        let compiled_yaml = outcome.yaml.take().unwrap_or_default();
        if affects_active_runtime {
            let runtime_dir = self.config_manager.runtime_dir();
            let previous_yaml = if self.supervisor.is_running() {
                tokio::fs::read_to_string(runtime_dir.join("active.yaml"))
                    .await
                    .ok()
            } else {
                None
            };
            let kernel = Arc::clone(&self.kernel);
            match CompilerPipeline::commit_yaml(
                compiled_yaml,
                outcome.logs.clone(),
                &runtime_dir,
                |candidate| {
                    let candidate_path = candidate.to_path_buf();
                    async move { kernel.validate_config(&candidate_path).await }
                },
            )
            .await
            {
                Ok(committed) => {
                    self.publish_compiled_metadata(&committed.yaml, Some(&compile_profile_id));
                    self.publish_compile_report_to_profiles(
                        &[],
                        &outcome.warnings,
                        &committed.logs,
                        &outcome.ignored_changes,
                    );
                    self.apply_committed_and_refresh_active(
                        &compile_profile_id,
                        previous_yaml.as_deref(),
                        &committed,
                        None,
                    )
                    .await?;
                    outcome.yaml = Some(committed.yaml);
                    Ok(outcome.into_report())
                }
                Err(diag) => {
                    let reason = diag.message.clone();
                    outcome.diagnostics = vec![diag];
                    self.publish_compile_report_to_profiles(
                        &outcome.diagnostics,
                        &outcome.warnings,
                        &outcome.logs,
                        &outcome.ignored_changes,
                    );
                    if self.supervisor.is_running() {
                        self.set_running_previous_revision(reason);
                    }
                    Ok(outcome.into_report())
                }
            }
        } else {
            if let Err(diags) = self.run_preflight_dry_run(&compiled_yaml).await {
                outcome.diagnostics = diags;
            } else {
                outcome.yaml = Some(compiled_yaml);
            }
            self.publish_compile_report_to_profiles(
                &outcome.diagnostics,
                &outcome.warnings,
                &outcome.logs,
                &outcome.ignored_changes,
            );
            Ok(outcome.into_report())
        }
    }

    /// Resolves the raw profile YAML and [`CompileContext`] used by previews and trial runs,
    /// substituting `draft` for the matching override.
    fn resolve_preview_inputs(
        &self,
        profile_id: Option<String>,
        draft: Option<(&OverrideTarget, String)>,
    ) -> Result<(String, CompileContext), CoreError> {
        let resolved_profile_id = profile_id
            .or_else(|| match &draft {
                Some((
                    OverrideTarget::ProfileRaw(id)
                    | OverrideTarget::ProfileMerge(id)
                    | OverrideTarget::ProfileScript(id),
                    _,
                )) => Some(id.clone()),
                _ => None,
            })
            .or_else(|| self.syncable.active_profile_id.clone());

        let (mut raw_yaml, mut ctx) = match resolved_profile_id {
            Some(id) => {
                let (_profile, raw, ctx) = self.build_compile_inputs(&id)?;
                (raw, ctx)
            }
            None => (
                "rules:\n  - MATCH,DIRECT\n".to_owned(),
                CompileContext {
                    inbound_policy: Default::default(),
                    profile_name: "preview".into(),
                    profile_merge_yaml: None,
                    profile_script: None,
                    global_merge_yaml: if self.syncable.global_merge_enabled {
                        read_optional_override(
                            &self.config_manager,
                            ConfigManager::GLOBAL_MERGE_FILE,
                        )?
                    } else {
                        None
                    },
                    global_script: if self.syncable.global_script_enabled {
                        read_optional_override(
                            &self.config_manager,
                            ConfigManager::GLOBAL_SCRIPT_FILE,
                        )?
                    } else {
                        None
                    },
                    quick_rules: self.syncable.effective_quick_rules(None),
                    runtime: self.build_runtime_injection_config(),
                },
            ),
        };

        if let Some((target, content)) = draft {
            match target {
                OverrideTarget::ProfileRaw(id) => {
                    raw_yaml = self.sources(&self.syncable, id)?.render(id, &content)?
                }
                OverrideTarget::ProfileMerge(_) => ctx.profile_merge_yaml = Some(content),
                OverrideTarget::ProfileScript(_) => ctx.profile_script = Some(content),
                OverrideTarget::GlobalMerge => ctx.global_merge_yaml = Some(content),
                OverrideTarget::GlobalScript => ctx.global_script = Some(content),
                OverrideTarget::ActiveRuntimeYaml => {
                    return Err(CoreError::InvalidInput(
                        "active runtime YAML cannot be supplied as a draft".into(),
                    ));
                }
            }
        }

        Ok((raw_yaml, ctx))
    }

    pub(super) async fn handle_preview_compile(
        &mut self,
        profile_id: Option<String>,
        draft: Option<(OverrideTarget, String)>,
    ) -> Result<OverrideCompileReport, CoreError> {
        let target = draft.as_ref().map(|(target, _)| target.clone());
        let (raw_yaml, ctx) = self.resolve_preview_inputs(
            profile_id,
            draft
                .as_ref()
                .map(|(target, content)| (target, content.clone())),
        )?;

        let report = self.run_compile_report_blocking(raw_yaml, ctx).await?;
        let mut outcome = match &target {
            Some(target) => split_report(target, report),
            None => split_report(&OverrideTarget::ActiveRuntimeYaml, report),
        };
        if !outcome.diagnostics.is_empty() {
            outcome.yaml = None;
            return Ok(outcome.into_report());
        }

        let compiled_yaml = outcome.yaml.take().unwrap_or_default();
        match self.run_preflight_dry_run(&compiled_yaml).await {
            Ok(()) => outcome.yaml = Some(compiled_yaml),
            Err(diags) => outcome.diagnostics = diags,
        }
        Ok(outcome.into_report())
    }

    pub(super) async fn handle_trial_override(
        &mut self,
        target: OverrideTarget,
        content: String,
    ) -> Result<StageTrial, CoreError> {
        let Some(stage) = override_stage_name(&target) else {
            return Err(CoreError::InvalidInput(
                "only Merge and Script overrides can be trial-run".into(),
            ));
        };
        let (raw_yaml, ctx) = self.resolve_preview_inputs(None, Some((&target, content)))?;
        let compiler = Arc::clone(&self.compiler);
        tokio::task::spawn_blocking(move || compiler.trial_stage(&raw_yaml, &ctx, stage))
            .await
            .map_err(|err| {
                CoreError::Compile(CompileDiagnostic {
                    stage: "trial".into(),
                    line: None,
                    column: None,
                    message: format!("trial worker task failed: {err}"),
                })
            })?
            .map_err(CoreError::Compile)
    }

    pub(super) async fn handle_set_global_overrides_enabled(
        &mut self,
        merge_enabled: Option<bool>,
        script_enabled: Option<bool>,
    ) -> Result<(), CoreError> {
        let prev_syncable = self.syncable.clone();
        if let Some(enabled) = merge_enabled {
            self.syncable.global_merge_enabled = enabled;
        }
        if let Some(enabled) = script_enabled {
            self.syncable.global_script_enabled = enabled;
        }

        // A failing override is normally skipped so the profile keeps running, but turning an
        // override on is an explicit request for it: reject the toggle if that override fails.
        let mut newly_enabled = Vec::new();
        if merge_enabled == Some(true) && !prev_syncable.global_merge_enabled {
            newly_enabled.push(OverrideTarget::GlobalMerge);
        }
        if script_enabled == Some(true) && !prev_syncable.global_script_enabled {
            newly_enabled.push(OverrideTarget::GlobalScript);
        }
        if !newly_enabled.is_empty() {
            let (raw_yaml, ctx) = match self.resolve_preview_inputs(None, None) {
                Ok(inputs) => inputs,
                Err(err) => {
                    self.syncable = prev_syncable;
                    return Err(err);
                }
            };
            let report = match self.run_compile_report_blocking(raw_yaml, ctx).await {
                Ok(report) => report,
                Err(err) => {
                    self.syncable = prev_syncable;
                    return Err(err);
                }
            };
            let enabled_stages: Vec<&str> = newly_enabled
                .iter()
                .filter_map(override_stage_name)
                .collect();
            if let Some(diag) = report
                .skipped
                .into_iter()
                .find(|diag| enabled_stages.contains(&diag.stage.as_str()))
            {
                self.syncable = prev_syncable;
                return Err(CoreError::Compile(diag));
            }
        }

        // Transactional: compile, preflight-validate, and reload BEFORE persisting `settings.toml`
        // and publishing UI snapshots; roll back on failure so broken overrides are never persisted.
        if let Err(err) = self.recompile_and_reload_if_active().await {
            self.syncable = prev_syncable;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_profiles(|profiles| {
            profiles.global_merge_enabled = self.syncable.global_merge_enabled;
            profiles.global_script_enabled = self.syncable.global_script_enabled;
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    pub(super) async fn handle_change_quick_rule(
        &mut self,
        id: &str,
        change: crate::QuickRuleChange,
    ) -> Result<(), CoreError> {
        let Some(index) = self
            .syncable
            .quick_rules
            .iter()
            .position(|entry| entry.id == id)
        else {
            return Err(CoreError::InvalidInput(
                "quick rule no longer exists".into(),
            ));
        };
        match change {
            crate::QuickRuleChange::Action(action) => {
                let entry = &self.syncable.quick_rules[index];
                self.handle_edit_quick_rule(entry.profile_id.clone(), entry.rule.clone(), action)
                    .await
            }
            crate::QuickRuleChange::Note(note) => {
                let mut next = self.syncable.quick_rules.clone();
                next[index].note = verve_config::QuickRule::normalize_note(&note)?;
                self.commit_quick_rules(next).await
            }
        }
    }

    pub(super) async fn handle_edit_quick_rule(
        &mut self,
        profile_id: Option<String>,
        rule: String,
        action: crate::QuickRuleAction,
    ) -> Result<(), CoreError> {
        use crate::QuickRuleAction;
        if let Some(id) = &profile_id {
            self.find_profile(id)?;
        }
        let rule = verve_config::QuickRule::normalize(&rule)
            .map_err(|err| CoreError::InvalidInput(err.to_string()))?;
        let mut next = self.syncable.quick_rules.clone();
        let in_scope = |entry: &verve_config::QuickRule| entry.profile_id == profile_id;
        let index = next
            .iter()
            .position(|entry| in_scope(entry) && entry.rule.eq_ignore_ascii_case(&rule));
        match (action, index) {
            (QuickRuleAction::Add, None) => next.insert(
                0,
                verve_config::QuickRule {
                    profile_id,
                    ..verve_config::QuickRule::from(rule.as_str())
                },
            ),
            (QuickRuleAction::Add, Some(i)) => next[i].enabled = true,
            (QuickRuleAction::Remove, Some(i)) => {
                next.remove(i);
            }
            (QuickRuleAction::SetEnabled(enabled), Some(i)) => next[i].enabled = enabled,
            (QuickRuleAction::MoveUp, Some(i)) => {
                if let Some(j) = next[..i].iter().rposition(in_scope) {
                    next.swap(i, j);
                }
            }
            (QuickRuleAction::MoveDown, Some(i)) => {
                if let Some(j) = next[i + 1..].iter().position(in_scope) {
                    next.swap(i, i + 1 + j);
                }
            }
            _ => return Ok(()),
        }
        self.commit_quick_rules(next).await
    }

    async fn commit_quick_rules(
        &mut self,
        next: Vec<verve_config::QuickRule>,
    ) -> Result<(), CoreError> {
        if next == self.syncable.quick_rules {
            return Ok(());
        }
        let active = self.syncable.active_profile_id.as_deref();
        let before = self.syncable.effective_quick_rules(active);
        let previous = std::mem::replace(&mut self.syncable.quick_rules, next);
        let reload = active.is_some() && before != self.syncable.effective_quick_rules(active);
        if reload && let Err(err) = self.recompile_and_reload_if_active().await {
            self.syncable.quick_rules = previous;
            return Err(err);
        }
        if let Err(err) = self.config_manager.save_syncable(&self.syncable) {
            self.syncable.quick_rules = previous;
            if reload {
                self.recompile_and_reload_if_active().await?;
            }
            return Err(err.into());
        }
        self.snapshots.publish_profiles(|profiles| {
            profiles.quick_rules = self.syncable.effective_quick_rules(None);
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(())
    }

    pub(super) async fn recompile_and_reload_if_active(&mut self) -> Result<(), CoreError> {
        if let Some(active_id) = self.syncable.active_profile_id.clone() {
            let _ = self
                .compile_reload_and_refresh_active(&active_id, None)
                .await?;
        }
        Ok(())
    }

    fn ensure_profile_merge_file_name(&mut self, profile_id: &str) -> Result<String, CoreError> {
        if let Some(existing) = self.find_profile(profile_id)?.merge_file_name.clone() {
            return Ok(existing);
        }
        let assigned = format!("{profile_id}.merge.yaml");
        let _ = self.config_manager.override_file_path(&assigned)?;
        let mut candidate = self.syncable.clone();
        let entry = candidate
            .profiles
            .iter_mut()
            .find(|p| p.id == profile_id)
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))?;
        entry.merge_file_name = Some(assigned.clone());
        candidate.normalize_and_validate()?;
        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(assigned)
    }

    fn ensure_profile_script_file_name(&mut self, profile_id: &str) -> Result<String, CoreError> {
        if let Some(existing) = self.find_profile(profile_id)?.script_file_name.clone() {
            return Ok(existing);
        }
        let assigned = format!("{profile_id}.script.js");
        let _ = self.config_manager.override_file_path(&assigned)?;
        let mut candidate = self.syncable.clone();
        let entry = candidate
            .profiles
            .iter_mut()
            .find(|p| p.id == profile_id)
            .ok_or_else(|| CoreError::ProfileNotFound(profile_id.to_owned()))?;
        entry.script_file_name = Some(assigned.clone());
        candidate.normalize_and_validate()?;
        self.syncable = candidate;
        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_profiles(|profiles| {
            profiles.profiles = self.syncable.profiles.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });
        Ok(assigned)
    }

    pub(super) fn publish_compile_report_to_profiles(
        &self,
        diagnostics: &[CompileDiagnostic],
        skipped: &[CompileDiagnostic],
        logs: &[verve_compiler::StageLog],
        ignored_changes: &[IgnoredFieldChange],
    ) {
        self.snapshots.publish_profiles(|profiles| {
            profiles.last_compile_diagnostic = diagnostics.first().cloned();
            profiles.last_compile_diagnostics = diagnostics.to_vec();
            profiles.last_compile_skipped = skipped.to_vec();
            profiles.last_compile_logs = logs.to_vec();
            profiles.ignored_changes = ignored_changes.to_vec();
        });
    }

    pub(super) fn build_compile_inputs(
        &self,
        id: &str,
    ) -> Result<(ProfileEntry, String, CompileContext), CoreError> {
        let (profile, raw, ctx) = self.raw_compile_inputs(id)?;
        if !self.syncable.profile_node_sources.contains_key(id) {
            return Ok((profile, raw, ctx));
        }
        let combined = self.sources(&self.syncable, id)?.render(id, &raw)?;
        Ok((profile, combined, ctx))
    }

    pub(super) fn raw_compile_inputs(
        &self,
        profile_id: &str,
    ) -> Result<(ProfileEntry, String, CompileContext), CoreError> {
        let profile = self.find_profile(profile_id)?.clone();

        let raw_yaml = self.config_manager.read_profile_yaml(&profile.file_name)?;
        let profile_merge_yaml = profile
            .merge_file_name
            .as_deref()
            .map(|file| read_optional_override(&self.config_manager, file))
            .transpose()?
            .flatten();
        let profile_script = profile
            .script_file_name
            .as_deref()
            .map(|file| read_optional_override(&self.config_manager, file))
            .transpose()?
            .flatten();

        let global_merge_yaml = if self.syncable.global_merge_enabled {
            read_optional_override(&self.config_manager, ConfigManager::GLOBAL_MERGE_FILE)?
        } else {
            None
        };
        let global_script = if self.syncable.global_script_enabled {
            read_optional_override(&self.config_manager, ConfigManager::GLOBAL_SCRIPT_FILE)?
        } else {
            None
        };

        let ctx = CompileContext {
            inbound_policy: self.inbound_policy(&profile)?,
            profile_name: profile.name.clone(),
            profile_merge_yaml,
            profile_script,
            global_merge_yaml,
            global_script,
            quick_rules: self
                .syncable
                .rule_library
                .resolve(&self.syncable, &profile.id),
            runtime: self.build_runtime_injection_config(),
        };

        Ok((profile, raw_yaml, ctx))
    }

    pub(super) async fn run_compile_report_blocking(
        &mut self,
        raw_yaml: String,
        ctx: CompileContext,
    ) -> Result<CompileReport, CoreError> {
        let compiler = Arc::clone(&self.compiler);
        tokio::task::spawn_blocking(move || compiler.compile_report(&raw_yaml, &ctx))
            .await
            .map_err(|err| {
                CoreError::Compile(CompileDiagnostic {
                    stage: "compile".into(),
                    line: None,
                    column: None,
                    message: format!("compile worker task failed: {err}"),
                })
            })
    }

    pub(super) async fn run_preflight_dry_run(
        &mut self,
        yaml: &str,
    ) -> Result<(), Vec<CompileDiagnostic>> {
        if let Some(ref bin) = self.config.kernel_binary_path
            && !bin.is_file()
        {
            return Ok(());
        }

        let runtime_dir = self.config_manager.runtime_dir();
        let yaml_bytes = yaml.as_bytes().to_vec();
        let temp_path = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&runtime_dir).map_err(|err| {
                vec![CompileDiagnostic {
                    stage: "preflight".into(),
                    line: None,
                    column: None,
                    message: format!("failed to prepare runtime directory: {err}"),
                }]
            })?;

            let mut candidate = tempfile::NamedTempFile::new_in(&runtime_dir).map_err(|err| {
                vec![CompileDiagnostic {
                    stage: "preflight".into(),
                    line: None,
                    column: None,
                    message: format!("failed to create preview candidate file: {err}"),
                }]
            })?;

            candidate.write_all(&yaml_bytes).map_err(|err| {
                vec![CompileDiagnostic {
                    stage: "preflight".into(),
                    line: None,
                    column: None,
                    message: format!("failed to write preview candidate file: {err}"),
                }]
            })?;
            candidate.as_file().sync_all().map_err(|err| {
                vec![CompileDiagnostic {
                    stage: "preflight".into(),
                    line: None,
                    column: None,
                    message: format!("failed to flush preview candidate file: {err}"),
                }]
            })?;

            Ok::<_, Vec<CompileDiagnostic>>(candidate.into_temp_path())
        })
        .await
        .map_err(|err| {
            vec![CompileDiagnostic {
                stage: "preflight".into(),
                line: None,
                column: None,
                message: format!("preflight dry-run worker failed: {err}"),
            }]
        })??;

        let res = self.kernel.validate_config(&temp_path).await;
        let _ = tokio::task::spawn_blocking(move || drop(temp_path)).await;

        res.map_err(config_diagnostics_to_compile_diags)
    }

    /// Compiles and preflight-validates `profile_id` with current in-memory settings WITHOUT
    /// committing `active.yaml` or overwriting `last_known_good.yaml`.
    ///
    /// Used before full kernel restarts or supervisor switches where `handle_start_kernel()` will
    /// perform the single authoritative commit so `last_known_good.yaml` preserves the pre-change
    /// working configuration.
    pub(super) async fn preflight_compile_profile(
        &mut self,
        profile_id: &str,
    ) -> Result<(), CoreError> {
        let (_profile, raw_yaml, ctx) = self.build_compile_inputs(profile_id)?;
        let report = self.run_compile_report_blocking(raw_yaml, ctx).await?;
        if !report.diagnostics.is_empty() {
            self.publish_compile_report_to_profiles(
                &report.diagnostics,
                &report.skipped,
                &report.logs,
                &report.ignored_changes,
            );
            let first = report
                .diagnostics
                .into_iter()
                .next()
                .unwrap_or(CompileDiagnostic {
                    stage: "compile".into(),
                    line: None,
                    column: None,
                    message: "configuration compilation failed".into(),
                });
            return Err(CoreError::Compile(first));
        }

        let yaml = report.yaml.unwrap_or_default();
        match self.run_preflight_dry_run(&yaml).await {
            Ok(()) => {
                self.publish_compile_report_to_profiles(
                    &[],
                    &report.skipped,
                    &report.logs,
                    &report.ignored_changes,
                );
                Ok(())
            }
            Err(diags) => {
                self.publish_compile_report_to_profiles(
                    &diags,
                    &report.skipped,
                    &report.logs,
                    &report.ignored_changes,
                );
                let first = diags.into_iter().next().unwrap_or(CompileDiagnostic {
                    stage: "preflight".into(),
                    line: None,
                    column: None,
                    message: "kernel preflight validation failed".into(),
                });
                Err(CoreError::Compile(first))
            }
        }
    }

    pub(super) async fn compile_and_commit_profile(
        &mut self,
        profile_id: &str,
    ) -> Result<(ProfileEntry, CommittedConfig), CoreError> {
        let (profile, raw_yaml, ctx) = self.build_compile_inputs(profile_id)?;
        let has_dns_policy = raw_profile_has_dns_policy(&raw_yaml);
        let report = self.run_compile_report_blocking(raw_yaml, ctx).await?;

        self.commit_profile_report(profile, has_dns_policy, report)
            .await
    }

    pub(super) async fn commit_profile_report(
        &mut self,
        profile: ProfileEntry,
        has_dns_policy: bool,
        report: CompileReport,
    ) -> Result<(ProfileEntry, CommittedConfig), CoreError> {
        if !report.diagnostics.is_empty() {
            self.publish_compile_report_to_profiles(
                &report.diagnostics,
                &report.skipped,
                &report.logs,
                &report.ignored_changes,
            );
            let first = report
                .diagnostics
                .into_iter()
                .next()
                .unwrap_or(CompileDiagnostic {
                    stage: "compile".into(),
                    line: None,
                    column: None,
                    message: "configuration compilation failed".into(),
                });
            return Err(CoreError::Compile(first));
        }

        let yaml = report.yaml.unwrap_or_default();
        let runtime_dir = self.config_manager.runtime_dir();
        let kernel = Arc::clone(&self.kernel);
        match CompilerPipeline::commit_yaml(yaml, report.logs.clone(), &runtime_dir, |candidate| {
            let candidate_path = candidate.to_path_buf();
            async move { kernel.validate_config(&candidate_path).await }
        })
        .await
        {
            Ok(committed) => {
                self.publish_compiled_metadata(&committed.yaml, Some(&profile.id));
                self.publish_compile_report_to_profiles(
                    &[],
                    &report.skipped,
                    &committed.logs,
                    &report.ignored_changes,
                );
                if self.syncable.active_profile_id.as_deref() == Some(profile.id.as_str()) {
                    self.snapshots.publish_runtime(|runtime| {
                        runtime.active_profile_has_dns_policy = has_dns_policy;
                    });
                }
                Ok((profile, committed))
            }
            Err(diag) => {
                self.publish_compile_report_to_profiles(
                    std::slice::from_ref(&diag),
                    &report.skipped,
                    &report.logs,
                    &report.ignored_changes,
                );
                Err(CoreError::Compile(diag))
            }
        }
    }

    pub(super) fn build_runtime_injection_config(&self) -> RuntimeInjectionConfig {
        runtime_for_config(
            &self.syncable,
            self.config.control_endpoint.clone(),
            self.local.tun_interface_name.clone(),
        )
    }
}

pub(super) fn runtime_for_config(
    syncable: &verve_config::SyncableConfig,
    endpoint: verve_kernel::ControlEndpoint,
    interface_name: Option<String>,
) -> RuntimeInjectionConfig {
    RuntimeInjectionConfig {
        mixed_port: syncable.mixed_port,
        allow_lan: syncable.allow_lan,
        ipv6: syncable.ipv6,
        mode: parse_proxy_mode(&syncable.proxy_mode),
        log_level: parse_log_level(&syncable.log_level),
        control_endpoint: endpoint,
        tun_enabled: syncable.tun_enabled,
        tun: TunInjectionConfig {
            stack: syncable.tun.stack.clone(),
            auto_route: syncable.tun.auto_route,
            strict_route: syncable.tun.strict_route,
            dns_hijack: syncable.tun.dns_hijack.clone(),
            mtu: syncable.tun.mtu,
            route_exclude_address: syncable.tun.route_exclude_address.clone(),
            interface_name,
            exclude_interface: syncable.tun.exclude_interface.clone(),
            include_interface: syncable.tun.include_interface.clone(),
            auto_detect_interface: syncable.tun.auto_detect_interface,
        },
        unified_delay: syncable.unified_delay,
        tcp_concurrent: syncable.tcp_concurrent,
        sniffer_mode: Some(syncable.effective_sniffer_mode()),
        find_process_mode: syncable.find_process_mode.clone(),
        dns: syncable.dns.clone(),
        external_controller: syncable.external_controller.clone(),
    }
}

/// Returns `true` when `raw_yaml` defines non-empty `dns.proxy-server-nameserver` or
/// `dns.nameserver-policy` entries (provider-specific DNS policies).
pub(super) fn raw_profile_has_dns_policy(raw_yaml: &str) -> bool {
    let Ok(value) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(raw_yaml) else {
        return false;
    };
    let Some(dns) = value.get("dns").and_then(serde_yaml_ng::Value::as_mapping) else {
        return false;
    };
    let has_proxy_ns = dns
        .get("proxy-server-nameserver")
        .and_then(serde_yaml_ng::Value::as_sequence)
        .is_some_and(|items| !items.is_empty());
    let has_ns_policy = dns
        .get("nameserver-policy")
        .and_then(serde_yaml_ng::Value::as_mapping)
        .is_some_and(|entries| !entries.is_empty());
    has_proxy_ns || has_ns_policy
}

/// Checks whether the currently active profile file on disk defines provider DNS policies.
pub(super) fn detect_active_profile_dns_policy(
    config_manager: &verve_config::ConfigManager,
    syncable: &verve_config::SyncableConfig,
) -> bool {
    let Some(active_id) = syncable.active_profile_id.as_deref() else {
        return false;
    };
    let Some(entry) = syncable.profiles.iter().find(|p| p.id == active_id) else {
        return false;
    };
    let Ok(path) = config_manager.profile_file_path(&entry.file_name) else {
        return false;
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    raw_profile_has_dns_policy(&raw)
}

/// Compiler stage that runs the override stored in `target`, if any.
fn override_stage_name(target: &OverrideTarget) -> Option<&'static str> {
    match target {
        OverrideTarget::GlobalMerge => Some("global-merge"),
        OverrideTarget::GlobalScript => Some("global-script"),
        OverrideTarget::ProfileMerge(_) => Some("profile-merge"),
        OverrideTarget::ProfileScript(_) => Some("profile-script"),
        OverrideTarget::ProfileRaw(_) | OverrideTarget::ActiveRuntimeYaml => None,
    }
}

/// A [`CompileReport`] split for the override editor: a failure of the override being
/// edited is an error, other skipped overrides are warnings.
struct EditorOutcome {
    yaml: Option<String>,
    diagnostics: Vec<CompileDiagnostic>,
    warnings: Vec<CompileDiagnostic>,
    logs: Vec<verve_compiler::StageLog>,
    ignored_changes: Vec<IgnoredFieldChange>,
}

impl EditorOutcome {
    fn into_report(self) -> OverrideCompileReport {
        let valid = self.diagnostics.is_empty();
        OverrideCompileReport {
            valid,
            diagnostics: self.diagnostics,
            warnings: self.warnings,
            logs: self.logs,
            ignored_changes: self.ignored_changes,
            compiled_yaml: if valid { self.yaml } else { None },
        }
    }
}

fn split_report(target: &OverrideTarget, report: CompileReport) -> EditorOutcome {
    let own_stage = override_stage_name(target);
    let (own, warnings): (Vec<_>, Vec<_>) = report
        .skipped
        .into_iter()
        .partition(|diag| Some(diag.stage.as_str()) == own_stage);
    let mut diagnostics = report.diagnostics;
    diagnostics.extend(own);
    EditorOutcome {
        yaml: report.yaml,
        diagnostics,
        warnings,
        logs: report.logs,
        ignored_changes: report.ignored_changes,
    }
}

pub(super) fn read_optional_override(
    manager: &ConfigManager,
    file_name: &str,
) -> Result<Option<String>, CoreError> {
    match manager.read_override_file(file_name) {
        Ok(content) => Ok(Some(content)),
        Err(verve_config::ConfigError::Io(err)) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(CoreError::Config(err)),
    }
}

fn ensure_file_exists(path: &Path) -> Result<(), CoreError> {
    if !path.exists() {
        verve_config::atomic_write_str(path, "")?;
    }
    Ok(())
}

fn config_diagnostics_to_compile_diags(diags: Vec<ConfigDiagnostic>) -> Vec<CompileDiagnostic> {
    if diags.is_empty() {
        return vec![CompileDiagnostic {
            stage: "preflight".into(),
            line: None,
            column: None,
            message: "kernel preflight validation failed".into(),
        }];
    }
    diags
        .into_iter()
        .map(|diag| CompileDiagnostic {
            stage: "preflight".into(),
            line: diag.line,
            column: diag.column,
            message: diag.message,
        })
        .collect()
}
