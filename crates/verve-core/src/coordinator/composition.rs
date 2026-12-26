//! Explicit profile source bindings and one-shot composition preview.
use super::{AppCoordinator, CoreError, ProxyKernel};
use std::{collections::BTreeMap, sync::Arc};
use verve_compiler::{
    CompileContext, CompileReport, CompilerPipeline,
    composition::{NodeOrigin, NodeSource, compose_nodes},
};
use verve_config::{ProfileEntry, SyncableConfig};

#[derive(Clone, PartialEq)]
pub(super) struct Sources {
    bindings: Vec<NodeSource>,
    documents: BTreeMap<String, String>,
}

impl Sources {
    pub(super) fn load(
        cfg: &SyncableConfig,
        base: &str,
        mut read: impl FnMut(&str) -> Result<String, CoreError>,
    ) -> Result<Self, CoreError> {
        let bindings = cfg
            .profile_node_sources
            .get(base)
            .cloned()
            .unwrap_or_default();
        let mut documents = BTreeMap::new();
        for binding in &bindings {
            let entry = cfg
                .profiles
                .iter()
                .find(|p| p.id == binding.profile_id)
                .ok_or_else(|| CoreError::ProfileNotFound(binding.profile_id.clone()))?;
            documents.insert(entry.id.clone(), read(&entry.file_name)?);
        }
        Ok(Self {
            bindings,
            documents,
        })
    }

    pub(super) fn render(&self, id: &str, raw: &str) -> Result<String, CoreError> {
        if self.bindings.is_empty() {
            return Ok(raw.into());
        }
        Ok(self.compose(id, raw)?.yaml)
    }

    fn compose(
        &self,
        id: &str,
        raw: &str,
    ) -> Result<verve_compiler::composition::Composition, CoreError> {
        compose_nodes(id, raw, &self.bindings, |key| {
            self.documents.get(key).map(String::as_str)
        })
        .map_err(|e| CoreError::InvalidInput(e.to_string()))
    }
}

/// Single-use candidate. Raw documents and rendered credentials stay private.
pub struct CompositionPreview {
    inputs: (ProfileEntry, String, CompileContext),
    sources: Sources,
    previous: Vec<NodeSource>,
    compiler: Arc<CompilerPipeline>,
    report: CompileReport,
    origins: BTreeMap<String, NodeOrigin>,
    provider_origins: BTreeMap<String, NodeOrigin>,
}

impl std::fmt::Debug for CompositionPreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompositionPreview")
            .field("imported", &self.origins.len())
            .finish_non_exhaustive()
    }
}

impl CompositionPreview {
    /// Imported inline providers by final name.
    pub fn provider_origins(&self) -> &BTreeMap<String, NodeOrigin> {
        &self.provider_origins
    }

    /// Imported node names and their source bindings.
    pub fn origins(&self) -> &BTreeMap<String, NodeOrigin> {
        &self.origins
    }
}

fn bind(cfg: &mut SyncableConfig, id: &str, list: Vec<NodeSource>) {
    if list.is_empty() {
        cfg.profile_node_sources.remove(id);
    } else {
        cfg.profile_node_sources.insert(id.to_owned(), list);
    }
}

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) fn sources(&self, cfg: &SyncableConfig, id: &str) -> Result<Sources, CoreError> {
        Sources::load(cfg, id, |name| {
            Ok(self.config_manager.read_profile_yaml(name)?)
        })
    }

    /// Preflight inactive dependents before touching the active configuration.
    pub(super) async fn refresh_dependents(
        &mut self,
        id: &str,
        applied: &mut Option<String>,
    ) -> Result<(), CoreError> {
        let dependents: Vec<_> = self.syncable.dependents_of(id).map(str::to_owned).collect();
        let active = self
            .syncable
            .active_profile_id
            .clone()
            .filter(|p| dependents.contains(p));
        for dependent in dependents {
            if Some(&dependent) != active.as_ref() {
                self.preflight_compile_profile(&dependent).await?;
            }
        }
        if let Some(target) = active {
            *applied = Some(target.clone());
            self.compile_reload_and_refresh_active(&target, None)
                .await?;
        }
        Ok(())
    }

    pub(super) async fn write_profile_draft(
        &mut self,
        id: &str,
        name: &str,
        content: &str,
    ) -> Result<(), CoreError> {
        if self.syncable.dependents_of(id).next().is_none() {
            if self.syncable.profile_node_sources.contains_key(id) {
                self.sources(&self.syncable, id)?.render(id, content)?;
            }
            self.config_manager.write_profile_yaml(name, content)?;
            return Ok(());
        }
        let previous = self.config_manager.read_profile_yaml(name)?;
        self.config_manager.write_profile_yaml(name, content)?;
        let mut applied = None;
        if let Err(err) = self.refresh_dependents(id, &mut applied).await {
            self.config_manager.write_profile_yaml(name, &previous)?;
            if let Some(target) = applied {
                self.compile_reload_and_refresh_active(&target, None)
                    .await?;
            }
            return Err(err);
        }
        Ok(())
    }

    pub(super) async fn preview_composition(
        &mut self,
        id: String,
        list: Vec<NodeSource>,
    ) -> Result<CompositionPreview, CoreError> {
        let inputs = self.raw_compile_inputs(&id)?;
        let previous = self
            .syncable
            .profile_node_sources
            .get(&id)
            .cloned()
            .unwrap_or_default();
        let mut cfg = self.syncable.clone();
        bind(&mut cfg, &id, list);
        cfg.validate_node_sources()?;
        let sources = self.sources(&cfg, &id)?;
        let (yaml, origins, provider_origins) = if sources.bindings.is_empty() {
            (inputs.1.clone(), BTreeMap::new(), BTreeMap::new())
        } else {
            let composed = sources.compose(&id, &inputs.1)?;
            (composed.yaml, composed.origins, composed.provider_origins)
        };
        let report = self
            .run_compile_report_blocking(yaml, inputs.2.clone())
            .await?;
        self.check_profile_candidate(&report).await?;
        Ok(CompositionPreview {
            inputs,
            sources,
            previous,
            compiler: self.compiler.clone(),
            report,
            origins,
            provider_origins,
        })
    }

    pub(super) async fn apply_composition(
        &mut self,
        c: CompositionPreview,
    ) -> Result<(), CoreError> {
        let id = &c.inputs.0.id;
        let mut cfg = self.syncable.clone();
        if !Arc::ptr_eq(&c.compiler, &self.compiler)
            || cfg
                .profile_node_sources
                .get(id)
                .cloned()
                .unwrap_or_default()
                != c.previous
            || self.raw_compile_inputs(id)? != c.inputs
        {
            return Err(CoreError::PreviewExpired);
        }
        bind(&mut cfg, id, c.sources.bindings.clone());
        cfg.validate_node_sources()?;
        if self.sources(&cfg, id)? != c.sources {
            return Err(CoreError::PreviewExpired);
        }
        let prepared = (self.syncable.active_profile_id.as_ref() == Some(id))
            .then_some((c.inputs.1, c.report));
        self.commit_profile_settings(cfg, prepared).await
    }

    pub(super) async fn check_profile_candidate(
        &mut self,
        report: &CompileReport,
    ) -> Result<(), CoreError> {
        if let Some(diag) = report.diagnostics.first() {
            return Err(CoreError::Compile(diag.clone()));
        }
        if let Some(yaml) = report.yaml.as_deref()
            && let Err(errors) = self.run_preflight_dry_run(yaml).await
        {
            return Err(errors
                .into_iter()
                .next()
                .map(CoreError::Compile)
                .unwrap_or(CoreError::PreviewExpired));
        }
        Ok(())
    }

    pub(super) async fn commit_profile_settings(
        &mut self,
        cfg: SyncableConfig,
        prepared: Option<(String, CompileReport)>,
    ) -> Result<(), CoreError> {
        if let Some((raw, report)) = prepared {
            let id = cfg
                .active_profile_id
                .as_deref()
                .ok_or(CoreError::PreviewExpired)?;
            if let Err(err) = self.apply_refreshed_profile(id, Some(report), &raw).await {
                self.compile_reload_and_refresh_active(id, None).await?;
                return Err(err);
            }
            if let Err(error) = self.config_manager.save_syncable(&cfg) {
                self.compile_reload_and_refresh_active(id, None).await?;
                return Err(error.into());
            }
        } else {
            self.config_manager.save_syncable(&cfg)?;
        }
        self.syncable = cfg;
        self.snapshots
            .publish_settings(|s| s.syncable = self.syncable.clone());
        Ok(())
    }
}
