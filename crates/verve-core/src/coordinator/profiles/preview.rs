//! A preview owns its candidate. Dropping the sheet discards the candidate without a second command.

use super::*;
use serde_yaml_ng::Value;
use std::collections::BTreeMap;
use verve_compiler::{CompileContext, CompileReport, CompilerPipeline};

/// Counts and a bounded sample of names. Endpoint parameters never appear here.
#[derive(Debug, Default)]
pub struct NamedChanges {
    /// New entries.
    pub added: usize,
    /// Disappearing entries.
    pub removed: usize,
    /// Existing names whose definitions changed.
    pub modified: usize,
    /// Up to eight additions.
    pub added_names: Vec<String>,
    /// Up to eight removals.
    pub removed_names: Vec<String>,
    /// Up to eight modified entries.
    pub modified_names: Vec<String>,
}

/// Differences between the two rendered configurations.
#[derive(Debug, Default)]
pub struct SubscriptionChanges {
    /// Whether the rendered documents differ semantically.
    pub runtime_changed: bool,
    /// Static nodes.
    pub proxies: NamedChanges,
    /// Policy groups.
    pub groups: NamedChanges,
    /// Old and new rule counts, including equal-length changes and reorders.
    pub rules: Option<(usize, usize)>,
    /// DNS configuration changed.
    pub dns: bool,
    /// Selected groups or members removed from the configuration.
    pub affected: Vec<String>,
    /// At least one other top-level field changed.
    pub other: bool,
    /// Number of skipped override stages on the candidate.
    pub skipped: usize,
    /// The remote candidate includes extra inbounds that still need device approval.
    pub pending_inbounds: bool,
}

/// Single-use transaction. Debug output intentionally omits the source and rendered data.
pub struct SubscriptionPreview {
    /// Summary for display.
    pub changes: SubscriptionChanges,
    /// Server returned HTTP 304.
    pub not_modified: bool,
    candidate: Box<Candidate>,
}

impl std::fmt::Debug for SubscriptionPreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubscriptionPreview")
            .field("not_modified", &self.not_modified)
            .finish_non_exhaustive()
    }
}

struct Candidate {
    sources: crate::coordinator::composition::Sources,
    inputs: (ProfileEntry, String, CompileContext),
    compiler: Arc<CompilerPipeline>,
    revision: u64,
    active: Option<String>,
    selections: Vec<(String, String)>,
    options: FetchOptions,
    url: String,
    details: FetchedSubscriptionDetails,
    diagnostics: Option<FetchDiagnostics>,
    prepared: Option<CompileReport>,
    created: Instant,
}

fn named<'a>(root: &'a Value, key: &str) -> BTreeMap<&'a str, &'a Value> {
    root.get(key)
        .and_then(Value::as_sequence)
        .into_iter()
        .flatten()
        .filter_map(|item| Some((item.get("name")?.as_str()?, item)))
        .collect()
}

fn compare(old: &BTreeMap<&str, &Value>, new: &BTreeMap<&str, &Value>) -> NamedChanges {
    let mut delta = NamedChanges::default();
    for (name, value) in new {
        match old.get(name) {
            None => {
                delta.added += 1;
                if delta.added_names.len() < 8 {
                    delta.added_names.push((*name).to_owned());
                }
            }
            Some(previous) if previous != value => {
                delta.modified += 1;
                if delta.modified_names.len() < 8 {
                    delta.modified_names.push((*name).to_owned());
                }
            }
            _ => {}
        }
    }
    for name in old.keys().filter(|n| !new.contains_key(*n)) {
        delta.removed += 1;
        if delta.removed_names.len() < 8 {
            delta.removed_names.push((*name).to_owned());
        }
    }
    delta
}

fn changes(
    before: &str,
    after: &str,
    selections: &[(String, String)],
) -> Result<SubscriptionChanges, CoreError> {
    let parse = |yaml: &str| {
        serde_yaml_ng::from_str::<Value>(yaml)
            .map_err(|_| CoreError::InvalidInput("Invalid compiled subscription".into()))
    };
    let mut old = parse(before)?;
    let mut new = parse(after)?;
    let old_groups = named(&old, "proxy-groups");
    let new_groups = named(&new, "proxy-groups");
    let mut delta = SubscriptionChanges {
        runtime_changed: old != new,
        groups: compare(&old_groups, &new_groups),
        proxies: compare(&named(&old, "proxies"), &named(&new, "proxies")),
        dns: old.get("dns") != new.get("dns"),
        ..Default::default()
    };
    for (group, member) in selections {
        let contains = |item: &&Value| {
            item.get("proxies")
                .and_then(Value::as_sequence)
                .is_some_and(|list| list.iter().any(|n| n.as_str() == Some(member.as_str())))
        };
        if let Some(previous) = old_groups.get(group.as_str())
            && new_groups
                .get(group.as_str())
                .is_none_or(|next| contains(previous) && !contains(next))
        {
            delta.affected.push(format!("{group} → {member}"));
        }
    }
    if old.get("rules") != new.get("rules") {
        let count = |v: &Value| {
            v.get("rules")
                .and_then(Value::as_sequence)
                .map_or(0, Vec::len)
        };
        delta.rules = Some((count(&old), count(&new)));
    }
    for value in [&mut old, &mut new] {
        if let Some(map) = value.as_mapping_mut() {
            for key in ["proxies", "proxy-groups", "rules", "dns"] {
                map.remove(key);
            }
        }
    }
    delta.other = old != new
        || (delta.runtime_changed
            && !delta.dns
            && delta.rules.is_none()
            && [&delta.proxies, &delta.groups]
                .iter()
                .all(|d| d.added + d.removed + d.modified == 0));
    Ok(delta)
}

impl Candidate {
    fn prepare(mut self, running: Option<String>) -> Result<SubscriptionPreview, CoreError> {
        let details = &self.details;
        let not_modified = details.not_modified;
        let mut summary = SubscriptionChanges::default();
        if !not_modified {
            let raw = &details.subscription.raw_yaml;
            validate_profile_yaml(raw)?;
            let render = |input: &str| {
                let report = self.compiler.compile_report(input, &self.inputs.2);
                if let Some(diag) = report.diagnostics.first() {
                    return Err(CoreError::Compile(diag.clone()));
                }
                if report.yaml.is_none() {
                    return Err(CoreError::InvalidInput(
                        "Missing rendered subscription".into(),
                    ));
                }
                Ok(report)
            };
            let prepared = render(&self.sources.render(&self.inputs.0.id, raw)?)?;
            let before = match running {
                Some(yaml) => yaml,
                None => render(&self.inputs.1)?.yaml.unwrap_or_default(),
            };
            summary = changes(
                &before,
                prepared.yaml.as_deref().unwrap_or_default(),
                &self.selections,
            )?;
            summary.skipped = prepared.skipped.len();
            summary.pending_inbounds = prepared
                .logs
                .iter()
                .any(|log| log.stage == "inbound-policy");
            self.prepared = Some(prepared);
        }
        Ok(SubscriptionPreview {
            changes: summary,
            not_modified,
            candidate: Box::new(self),
        })
    }
}

impl<K: ProxyKernel> AppCoordinator<K> {
    fn preview_selections(&self, id: &str) -> Vec<(String, String)> {
        if self.syncable.active_profile_id.as_deref() != Some(id) {
            return Vec::new();
        }
        self.snapshots
            .snapshot()
            .proxies
            .groups
            .iter()
            .filter_map(|g| Some((g.name.clone(), g.now.clone()?)))
            .collect()
    }

    pub(super) fn preview_subscription(
        &self,
        id: String,
        mut reply: oneshot::Sender<Result<SubscriptionPreview, CoreError>>,
    ) {
        let sources = match self.sources(&self.syncable, &id) {
            Ok(s) => s,
            Err(err) => {
                let _ = reply.send(Err(err));
                return;
            }
        };
        let (inputs, (url, options)) = match self
            .build_compile_inputs(&id)
            .and_then(|inputs| Ok((inputs, self.prepare_remote_fetch_options(&id)?)))
        {
            Ok(pair) => pair,
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        let compiler = self.compiler.clone();
        let revision = self.snapshots.snapshot().profiles.revision;
        let active_id = self.syncable.active_profile_id.clone();
        let selections = self.preview_selections(&id);
        let active = (self.syncable.active_profile_id.as_deref() == Some(&id)
            && self.supervisor.is_running())
        .then(|| self.config_manager.runtime_dir().join("active.yaml"));
        let fetcher = self.subscription_fetcher.clone();
        let probe = self.capture_route_probe_inputs();
        let memory = self.fetch_route_memory.clone();
        let cancel = self.shutdown_token.child_token();
        tokio::spawn(async move {
            let prepare = async {
                let routes = resolve_fetch_routes_async(probe).await;
                let outcome = fetch_with_route_fallback_with_diagnostics(
                    fetcher.as_ref(),
                    &url,
                    &options,
                    &routes,
                    &memory,
                )
                .await;
                let details = outcome.result?;
                let running = match active {
                    Some(path) => tokio::fs::read_to_string(path).await.ok(),
                    None => None,
                };
                let candidate = Candidate {
                    sources,
                    inputs,
                    compiler,
                    revision,
                    active: active_id,
                    selections,
                    options,
                    url,
                    details,
                    diagnostics: outcome.diagnostics,
                    prepared: None,
                    created: Instant::now(),
                };
                tokio::task::spawn_blocking(move || candidate.prepare(running))
                    .await
                    .map_err(|_| CoreError::ChannelClosed)?
            };
            let result = tokio::select! {
                _ = cancel.cancelled() => Err(CoreError::ChannelClosed),
                _ = reply.closed() => return,
                res = prepare => res,
            };
            let _ = reply.send(result);
        });
    }

    pub(super) async fn apply_subscription(
        &mut self,
        preview: SubscriptionPreview,
    ) -> Result<ProfileEntry, CoreError> {
        let c = *preview.candidate;
        let id = &c.inputs.0.id;
        if c.created.elapsed() > Duration::from_secs(600)
            || !Arc::ptr_eq(&c.compiler, &self.compiler)
            || self.in_flight_profile_refreshes.contains_key(id)
            || c.active != self.syncable.active_profile_id
            || c.revision != self.snapshots.snapshot().profiles.revision
            || c.selections != self.preview_selections(id)
            || c.sources != self.sources(&self.syncable, id)?
            || c.inputs != self.build_compile_inputs(id)?
            || c.options != self.prepare_remote_fetch_options(id)?.1
        {
            return Err(CoreError::PreviewExpired);
        }
        self.finish_refresh(
            id,
            &c.url,
            FetchOutcome {
                result: Ok(c.details),
                diagnostics: c.diagnostics,
            },
            c.prepared,
        )
        .await
    }

    pub(in crate::coordinator) async fn apply_refreshed_profile(
        &mut self,
        id: &str,
        prepared: Option<CompileReport>,
        raw: &str,
    ) -> Result<(), CoreError> {
        let Some(report) = prepared else {
            return self
                .compile_reload_and_refresh_active(id, None)
                .await
                .map(|_| ());
        };
        let previous =
            tokio::fs::read_to_string(self.config_manager.runtime_dir().join("active.yaml"))
                .await
                .ok();
        let (_, committed) = self
            .commit_profile_report(
                self.find_profile(id)?.clone(),
                crate::coordinator::overrides::raw_profile_has_dns_policy(raw),
                report,
            )
            .await?;
        self.apply_committed_and_refresh_active(id, previous.as_deref(), &committed, None)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_loss_of_selection_and_equal_length_rule_change() {
        let old = "proxy-groups: [{name: Auto, proxies: [London, Paris]}]\nrules: [a, b]\n";
        let new = "proxy-groups: [{name: Auto, proxies: [Paris]}]\nrules: [b, a]\n";
        let delta = changes(old, new, &[("Auto".into(), "London".into())]).unwrap();
        assert_eq!(delta.affected, ["Auto → London"]);
        assert_eq!(delta.rules, Some((2, 2)));
        assert_eq!(delta.groups.modified, 1);
        assert!(!delta.other);
    }
}
