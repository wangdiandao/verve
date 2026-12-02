//! Override file editing, live preview compilation, quick rules, and compiler pipeline orchestration.

use std::io::{ErrorKind, Write};
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use verve_compiler::{
    CommittedConfig, CompileContext, CompileDiagnostic, CompileReport, CompilerPipeline,
    RuntimeInjectionConfig, TunInjectionConfig, insert_quick_rule_dedup, normalize_quick_rule,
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
                self.config_manager
                    .write_profile_yaml(&file_name, &content)?;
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
            let mut ctx = CompileContext {
                profile_name: "global-preview".into(),
                profile_merge_yaml: None,
                profile_script: None,
                global_merge_yaml: matches!(target, OverrideTarget::GlobalMerge)
                    .then_some(content.clone()),
                global_script: matches!(target, OverrideTarget::GlobalScript).then_some(content),
                quick_rules: self.syncable.quick_rules.clone(),
                runtime: self.build_runtime_injection_config(),
            };
            if matches!(target, OverrideTarget::GlobalMerge) && self.syncable.global_script_enabled
            {
                ctx.global_script = read_optional_override(
                    &self.config_manager,
                    ConfigManager::GLOBAL_SCRIPT_FILE,
                )?;
            }
            if matches!(target, OverrideTarget::GlobalScript) && self.syncable.global_merge_enabled
            {
                ctx.global_merge_yaml =
                    read_optional_override(&self.config_manager, ConfigManager::GLOBAL_MERGE_FILE)?;
            }
            let report = self
                .run_compile_report_blocking("rules:\n  - MATCH,DIRECT\n".to_owned(), ctx)
                .await?;
            self.publish_compile_report_to_profiles(&report.diagnostics, &report.logs);
            return Ok(OverrideCompileReport {
                valid: report.diagnostics.is_empty(),
                diagnostics: report.diagnostics,
                logs: report.logs,
                compiled_yaml: report.yaml,
            });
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
        if !report.diagnostics.is_empty() {
            self.publish_compile_report_to_profiles(&report.diagnostics, &report.logs);
            return Ok(OverrideCompileReport {
                valid: false,
                diagnostics: report.diagnostics,
                logs: report.logs,
                compiled_yaml: None,
            });
        }

        let compiled_yaml = report.yaml.unwrap_or_default();
        if affects_active_runtime {
            let runtime_dir = self.config_manager.runtime_dir();
            let kernel = Arc::clone(&self.kernel);
            match CompilerPipeline::commit_yaml(
                compiled_yaml,
                report.logs.clone(),
                &runtime_dir,
                |candidate| {
                    let candidate_path = candidate.to_path_buf();
                    async move { kernel.validate_config(&candidate_path).await }
                },
            )
            .await
            {
                Ok(committed) => {
                    self.publish_compile_report_to_profiles(&[], &committed.logs);
                    if self.supervisor.is_running() {
                        self.reload_or_rollback_active(&committed).await?;
                        self.apply_saved_selections(&compile_profile_id).await;
                        if let Err(err) = self.refresh_proxies_internal().await {
                            tracing::warn!(
                                profile_id = %compile_profile_id,
                                error = %err,
                                "post-reload proxy topology refresh failed transiently after override save"
                            );
                        }
                    }
                    Ok(OverrideCompileReport {
                        valid: true,
                        diagnostics: Vec::new(),
                        logs: committed.logs,
                        compiled_yaml: Some(committed.yaml),
                    })
                }
                Err(diag) => {
                    let diags = vec![diag];
                    self.publish_compile_report_to_profiles(&diags, &report.logs);
                    Ok(OverrideCompileReport {
                        valid: false,
                        diagnostics: diags,
                        logs: report.logs,
                        compiled_yaml: None,
                    })
                }
            }
        } else {
            match self.run_preflight_dry_run(&compiled_yaml).await {
                Ok(()) => {
                    self.publish_compile_report_to_profiles(&[], &report.logs);
                    Ok(OverrideCompileReport {
                        valid: true,
                        diagnostics: Vec::new(),
                        logs: report.logs,
                        compiled_yaml: Some(compiled_yaml),
                    })
                }
                Err(diags) => {
                    self.publish_compile_report_to_profiles(&diags, &report.logs);
                    Ok(OverrideCompileReport {
                        valid: false,
                        diagnostics: diags,
                        logs: report.logs,
                        compiled_yaml: None,
                    })
                }
            }
        }
    }

    pub(super) async fn handle_preview_compile(
        &mut self,
        profile_id: Option<String>,
        draft: Option<(OverrideTarget, String)>,
    ) -> Result<OverrideCompileReport, CoreError> {
        if let Some((OverrideTarget::ActiveRuntimeYaml, _)) = &draft {
            return Err(CoreError::InvalidInput(
                "active runtime YAML cannot be supplied as a preview draft".into(),
            ));
        }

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
                    quick_rules: self.syncable.quick_rules.clone(),
                    runtime: self.build_runtime_injection_config(),
                },
            ),
        };

        if let Some((target, content)) = draft {
            match target {
                OverrideTarget::ProfileRaw(_) => raw_yaml = content,
                OverrideTarget::ProfileMerge(_) => ctx.profile_merge_yaml = Some(content),
                OverrideTarget::ProfileScript(_) => ctx.profile_script = Some(content),
                OverrideTarget::GlobalMerge => ctx.global_merge_yaml = Some(content),
                OverrideTarget::GlobalScript => ctx.global_script = Some(content),
                OverrideTarget::ActiveRuntimeYaml => unreachable!("checked above"),
            }
        }

        let report = self.run_compile_report_blocking(raw_yaml, ctx).await?;
        if !report.diagnostics.is_empty() {
            return Ok(OverrideCompileReport {
                valid: false,
                diagnostics: report.diagnostics,
                logs: report.logs,
                compiled_yaml: None,
            });
        }

        let compiled_yaml = report.yaml.unwrap_or_default();
        match self.run_preflight_dry_run(&compiled_yaml).await {
            Ok(()) => Ok(OverrideCompileReport {
                valid: true,
                diagnostics: Vec::new(),
                logs: report.logs,
                compiled_yaml: Some(compiled_yaml),
            }),
            Err(diags) => Ok(OverrideCompileReport {
                valid: false,
                diagnostics: diags,
                logs: report.logs,
                compiled_yaml: None,
            }),
        }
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

    pub(super) async fn handle_add_quick_rule(&mut self, rule: String) -> Result<(), CoreError> {
        let normalized = normalize_quick_rule(&rule).map_err(CoreError::InvalidInput)?;
        let prev_syncable = self.syncable.clone();
        if !insert_quick_rule_dedup(&mut self.syncable.quick_rules, normalized) {
            return Ok(());
        }

        // Transactional: compile, preflight-validate, and reload BEFORE persisting `settings.toml`
        // and publishing snapshots; roll back on failure.
        if let Err(err) = self.recompile_and_reload_if_active().await {
            self.syncable = prev_syncable;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_profiles(|profiles| {
            profiles.quick_rules = self.syncable.quick_rules.clone();
        });
        self.snapshots.publish_settings(|settings| {
            settings.syncable = self.syncable.clone();
        });

        Ok(())
    }

    pub(super) async fn handle_remove_quick_rule(&mut self, rule: String) -> Result<(), CoreError> {
        let trimmed = rule.trim();
        let prev_syncable = self.syncable.clone();
        let before = self.syncable.quick_rules.len();
        self.syncable
            .quick_rules
            .retain(|existing| !existing.eq_ignore_ascii_case(trimmed));
        if self.syncable.quick_rules.len() == before {
            return Ok(());
        }

        // Transactional: compile, preflight-validate, and reload BEFORE persisting `settings.toml`
        // and publishing snapshots; roll back on failure.
        if let Err(err) = self.recompile_and_reload_if_active().await {
            self.syncable = prev_syncable;
            return Err(err);
        }

        self.config_manager.save_syncable(&self.syncable)?;
        self.snapshots.publish_profiles(|profiles| {
            profiles.quick_rules = self.syncable.quick_rules.clone();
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
        logs: &[verve_compiler::StageLog],
    ) {
        self.snapshots.publish_profiles(|profiles| {
            profiles.last_compile_diagnostic = diagnostics.first().cloned();
            profiles.last_compile_diagnostics = diagnostics.to_vec();
            profiles.last_compile_logs = logs.to_vec();
        });
    }

    pub(super) fn build_compile_inputs(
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
            profile_name: profile.name.clone(),
            profile_merge_yaml,
            profile_script,
            global_merge_yaml,
            global_script,
            quick_rules: self.syncable.quick_rules.clone(),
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

    async fn run_preflight_dry_run(&mut self, yaml: &str) -> Result<(), Vec<CompileDiagnostic>> {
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
            self.publish_compile_report_to_profiles(&report.diagnostics, &report.logs);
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
                self.publish_compile_report_to_profiles(&[], &report.logs);
                Ok(())
            }
            Err(diags) => {
                self.publish_compile_report_to_profiles(&diags, &report.logs);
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
        let report = self.run_compile_report_blocking(raw_yaml, ctx).await?;

        if !report.diagnostics.is_empty() {
            self.publish_compile_report_to_profiles(&report.diagnostics, &report.logs);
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
                self.publish_compile_report_to_profiles(&[], &committed.logs);
                Ok((profile, committed))
            }
            Err(diag) => {
                self.publish_compile_report_to_profiles(std::slice::from_ref(&diag), &report.logs);
                Err(CoreError::Compile(diag))
            }
        }
    }

    pub(super) fn build_runtime_injection_config(&self) -> RuntimeInjectionConfig {
        RuntimeInjectionConfig {
            mixed_port: self.syncable.mixed_port,
            allow_lan: self.syncable.allow_lan,
            ipv6: self.syncable.ipv6,
            mode: parse_proxy_mode(&self.syncable.proxy_mode),
            log_level: parse_log_level(&self.syncable.log_level),
            control_endpoint: self.config.control_endpoint.clone(),
            tun_enabled: self.syncable.tun_enabled,
            tun: TunInjectionConfig {
                stack: self.syncable.tun.stack.clone(),
                auto_route: self.syncable.tun.auto_route,
                strict_route: self.syncable.tun.strict_route,
                dns_hijack: self.syncable.tun.dns_hijack.clone(),
                mtu: self.syncable.tun.mtu,
                route_exclude_address: self.syncable.tun.route_exclude_address.clone(),
                interface_name: self.local.tun_interface_name.clone(),
            },
            unified_delay: self.syncable.unified_delay,
            dns: self.syncable.dns.clone(),
            external_controller: self.syncable.external_controller.clone(),
        }
    }
}

fn read_optional_override(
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
