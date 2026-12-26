//! Preflight every affected profile before changing the shared rule library.
use super::{AppCoordinator, CoreError, ProxyKernel, profiles::sha256_hex};
use std::{collections::BTreeMap, sync::Arc};
use verve_compiler::{CompileContext, CompileReport, CompilerPipeline};
use verve_config::{SyncableConfig, rule_library::RuleLibrary};

/// A reviewed edit and the inputs it depends on. Only the active report is retained.
pub struct FragmentPreview {
    before: RuleLibrary,
    after: RuleLibrary,
    inputs: BTreeMap<String, (String, CompileContext)>,
    active: Option<String>,
    compiler: Arc<CompilerPipeline>,
    prepared: Option<(String, CompileReport)>,
}

impl FragmentPreview {
    /// Profile IDs whose compiled rules change, in deterministic order.
    pub fn affected(&self) -> impl Iterator<Item = &str> {
        self.inputs.keys().map(String::as_str)
    }
}

impl std::fmt::Debug for FragmentPreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FragmentPreview")
            .field("affected", &self.inputs.len())
            .finish_non_exhaustive()
    }
}

fn changes(config: &SyncableConfig, next: &RuleLibrary) -> BTreeMap<String, Vec<String>> {
    config
        .profiles
        .iter()
        .filter_map(|p| {
            let rules = next.resolve(config, &p.id);
            (rules != config.rule_library.resolve(config, &p.id)).then(|| (p.id.clone(), rules))
        })
        .collect()
}

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) async fn preview_rule_library(
        &mut self,
        mut next: RuleLibrary,
    ) -> Result<FragmentPreview, CoreError> {
        next.normalize(&self.syncable.profiles)?;
        let mut inputs = BTreeMap::new();
        let mut prepared = None;
        for (id, rules) in changes(&self.syncable, &next) {
            let (_, raw, mut ctx) = self.build_compile_inputs(&id)?;
            ctx.quick_rules = rules;
            let report = self
                .run_compile_report_blocking(raw.clone(), ctx.clone())
                .await?;
            self.check_profile_candidate(&report).await?;
            inputs.insert(id.clone(), (sha256_hex(&raw), ctx));
            if Some(&id) == self.syncable.active_profile_id.as_ref() {
                prepared = Some((raw, report));
            }
        }
        Ok(FragmentPreview {
            before: self.syncable.rule_library.clone(),
            after: next,
            inputs,
            prepared,
            active: self.syncable.active_profile_id.clone(),
            compiler: self.compiler.clone(),
        })
    }

    pub(super) async fn apply_rule_library(
        &mut self,
        preview: FragmentPreview,
    ) -> Result<(), CoreError> {
        if !Arc::ptr_eq(&self.compiler, &preview.compiler)
            || preview.active != self.syncable.active_profile_id
            || preview.before != self.syncable.rule_library
        {
            return Err(CoreError::PreviewExpired);
        }
        let mut candidate = self.syncable.clone();
        candidate.rule_library = preview.after;
        candidate.rule_library.normalize(&candidate.profiles)?;
        let effective = changes(&self.syncable, &candidate.rule_library);
        if effective.len() != preview.inputs.len() {
            return Err(CoreError::PreviewExpired);
        }
        for (id, rules) in effective {
            let (_, raw, mut ctx) = self.build_compile_inputs(&id)?;
            ctx.quick_rules = rules;
            if preview.inputs.get(&id) != Some(&(sha256_hex(&raw), ctx)) {
                return Err(CoreError::PreviewExpired);
            }
        }
        self.commit_profile_settings(candidate, preview.prepared)
            .await
    }
}
