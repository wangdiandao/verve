//! Session-local evidence for a quick rule. No connections are generated or closed here.
use crate::{AppSnapshot, QuickRuleAction};
use std::{collections::HashSet, sync::Arc};
use verve_config::{
    QuickRule,
    rule_preview::{CompiledRules, RuleOrigin, Source},
};
use verve_kernel::{ConnectionInfo, ProxyMode};

/// The outcome of comparing one fresh connection to the submitted rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Both the matching rule and the outbound policy are confirmed.
    Verified,
    /// The kernel used another predicate or policy.
    Different,
    /// The kernel did not provide enough evidence.
    Unknown,
}

/// A saved edit and the first comparable connection after the save.
pub struct Verification {
    original: ConnectionInfo,
    saved: QuickRule,
    resumed: bool,
    session: Option<i64>,
    compiled: Option<Arc<CompiledRules>>,
    after: u64,
    excluded: HashSet<String>,
    observed: Option<(ConnectionInfo, Option<RuleOrigin>, Verdict)>,
    stale: bool,
}

fn target(c: &ConnectionInfo) -> &str {
    [
        c.sniff_host.trim(),
        c.host.trim(),
        c.destination_ip.as_deref().unwrap_or_default().trim(),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_default()
}

fn same_target(a: &ConnectionInfo, b: &ConnectionInfo) -> bool {
    !target(a).is_empty()
        && target(a).eq_ignore_ascii_case(target(b))
        && a.destination_port == b.destination_port
        && a.network.eq_ignore_ascii_case(&b.network)
        && if !a.process_path.is_empty() {
            a.process_path.eq_ignore_ascii_case(&b.process_path)
        } else {
            a.process.is_empty() || a.process.eq_ignore_ascii_case(&b.process)
        }
}

impl Verification {
    /// Pin the successful commit, including existing IDs regardless of kernel clock skew.
    pub fn begin(
        original: ConnectionInfo,
        saved: QuickRule,
        resumed: bool,
        after: u64,
        snapshot: &AppSnapshot,
    ) -> Self {
        let excluded = snapshot
            .activity
            .connections
            .iter()
            .chain(snapshot.activity.closed_connections.iter().map(|c| &c.info))
            .map(|c| c.id.clone())
            .collect();
        let mut check = Self {
            original,
            saved,
            resumed,
            after,
            excluded,
            observed: None,
            stale: false,
            session: snapshot.runtime.kernel_started_at_unix_secs,
            compiled: snapshot.profiles.compiled_rules.clone(),
        };
        check.observe(snapshot);
        check
    }

    /// Record only the first new connection in the original routing session.
    pub fn observe(&mut self, snapshot: &AppSnapshot) {
        if self.stale || self.observed.is_some() {
            return;
        }
        let runtime = &snapshot.runtime;
        let config = &snapshot.settings.syncable;
        let Some(active) = &self.compiled else {
            self.stale = true;
            return;
        };
        if !runtime.kernel_running
            || runtime.running_previous_revision.is_some()
            || runtime.kernel_started_at_unix_secs != self.session
            || runtime.proxy_mode != ProxyMode::Rule
            || config.active_profile_id.as_ref() != Some(&active.profile_id)
            || runtime.active_profile_id.as_ref() != Some(&active.profile_id)
            || self
                .saved
                .profile_id
                .as_ref()
                .is_some_and(|id| id != &active.profile_id)
            || snapshot
                .profiles
                .compiled_rules
                .as_ref()
                .is_none_or(|next| !Arc::ptr_eq(active, next))
        {
            self.stale = true;
            return;
        }
        let Some(hit) = snapshot
            .activity
            .connections
            .iter()
            .chain(snapshot.activity.closed_connections.iter().map(|c| &c.info))
            .filter(|c| {
                c.start_unix_ms > self.after
                    && !c.id.is_empty()
                    && c.id != self.original.id
                    && !self.excluded.contains(&c.id)
                    && same_target(&self.original, c)
            })
            .min_by_key(|c| c.start_unix_ms)
        else {
            return;
        };
        let origin = active.origin(config, &hit.rule, &hit.rule_payload);
        // Mihomo appends each enclosing selector to the chain on return from the outbound.
        let verdict = match (&origin, hit.chains.last()) {
            (Some(found), Some(policy)) if !policy.is_empty() => {
                let source = if self.saved.profile_id.is_some() {
                    Source::Profile
                } else {
                    Source::Global
                };
                if found.source == source
                    && active.rules[found.position - 1] == self.saved.rule
                    && policy == &found.policy
                {
                    Verdict::Verified
                } else {
                    Verdict::Different
                }
            }
            _ => Verdict::Unknown,
        };
        self.observed = Some((hit.clone(), origin, verdict));
        self.excluded.clear();
    }

    /// Original connection retained for comparison.
    pub fn original(&self) -> &ConnectionInfo {
        &self.original
    }
    /// Whether a change of routing context prevented verification.
    pub fn stale(&self) -> bool {
        self.stale
    }
    /// Captured kernel evidence, if available.
    pub fn result(&self) -> Option<(&ConnectionInfo, Option<&RuleOrigin>, Verdict)> {
        self.observed.as_ref().map(|(c, o, v)| (c, o.as_ref(), *v))
    }
    /// Saved rule including scope and persistent ID.
    pub fn saved(&self) -> &QuickRule {
        &self.saved
    }
    /// Undo only while the same rule is still enabled and unchanged.
    pub fn undo(&self, entries: &[QuickRule]) -> Option<QuickRuleAction> {
        entries.contains(&self.saved).then_some(if self.resumed {
            QuickRuleAction::SetEnabled(false)
        } else {
            QuickRuleAction::Remove
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use verve_kernel::ClosedConnectionInfo;

    fn connection(id: &str, start: u64) -> ConnectionInfo {
        ConnectionInfo {
            id: id.into(),
            host: "127.0.0.1".into(),
            sniff_host: "docs.example.org".into(),
            destination_ip: None,
            destination_port: Some(443),
            network: "tcp".into(),
            conn_type: "HTTP".into(),
            rule: "DomainSuffix".into(),
            rule_payload: "example.org".into(),
            chains: vec!["edge".into(), "Work".into()],
            start_unix_ms: start,
            source_ip: String::new(),
            source_port: String::new(),
            process: "browser".into(),
            process_path: String::new(),
            upload_bytes: 0,
            download_bytes: 0,
            upload_bps: 0,
            download_bps: 0,
        }
    }

    fn fixture(extra: &[&str]) -> (AppSnapshot, QuickRule) {
        let mut state = AppSnapshot::default();
        let runtime = Arc::make_mut(&mut state.runtime);
        runtime.kernel_running = true;
        runtime.active_profile_id = Some("p".into());
        runtime.kernel_started_at_unix_secs = Some(1);
        let entry = QuickRule::from("DOMAIN-SUFFIX,example.org,Work");
        let config = &mut Arc::make_mut(&mut state.settings).syncable;
        config.active_profile_id = Some("p".into());
        config.quick_rules.push(entry.clone());
        let mut rules = vec![entry.rule.clone()];
        rules.extend(extra.iter().map(|s| s.to_string()));
        Arc::make_mut(&mut state.profiles).compiled_rules =
            Some(Arc::new(CompiledRules::new("p", rules)));
        (state, entry)
    }

    #[test]
    fn excludes_baseline_other_apps_and_old_records_and_keeps_closed_result() {
        let (mut state, entry) = fixture(&[]);
        let old = connection("original", 1);
        let mut list = vec![old.clone(), connection("preexisting", 200)];
        Arc::make_mut(&mut state.activity).connections = Arc::new(list.clone());
        let mut check = Verification::begin(old, entry.clone(), false, 100, &state);
        let mut different = connection("other", 111);
        different.process = "other.exe".into();
        list.extend([different, connection("early", 100)]);
        Arc::make_mut(&mut state.activity).connections = Arc::new(list);
        check.observe(&state);
        assert!(check.result().is_none());
        Arc::make_mut(&mut state.activity).closed_connections = Arc::new(
            [ClosedConnectionInfo {
                info: connection("new", 120),
                closed_unix_ms: 125,
            }]
            .into(),
        );
        check.observe(&state);
        let (hit, origin, verdict) = check.result().unwrap();
        assert_eq!(hit.id, "new");
        assert_eq!(origin.unwrap().position, 1);
        assert_eq!(verdict, Verdict::Verified);
        assert_eq!(check.undo(&[entry]), Some(QuickRuleAction::Remove));
        assert!(check.undo(&[]).is_none());
    }

    #[test]
    fn ambiguous_predicates_stale_revisions_and_session_changes_never_verify() {
        let (mut state, entry) = fixture(&["DOMAIN-SUFFIX,example.org,DIRECT"]);
        let mut check = Verification::begin(connection("old", 1), entry.clone(), true, 100, &state);
        assert_eq!(
            check.undo(std::slice::from_ref(&entry)),
            Some(QuickRuleAction::SetEnabled(false))
        );
        let mut stale =
            Verification::begin(connection("old", 1), entry.clone(), false, 100, &state);
        let mut switched = Verification::begin(connection("old", 1), entry, false, 100, &state);
        Arc::make_mut(&mut state.activity).connections = Arc::new(vec![connection("new", 110)]);
        check.observe(&state);
        assert_eq!(check.result().unwrap().2, Verdict::Unknown);
        Arc::make_mut(&mut state.runtime).running_previous_revision = Some("reload".into());
        stale.observe(&state);
        assert!(stale.stale());
        let runtime = Arc::make_mut(&mut state.runtime);
        runtime.running_previous_revision = None;
        runtime.kernel_started_at_unix_secs = Some(2);
        switched.observe(&state);
        assert!(switched.stale());
    }

    #[test]
    fn reports_a_different_policy_and_identifies_an_explicit_rule_set() {
        for is_set in [false, true] {
            let (mut state, entry) = fixture(&["RULE-SET,sites,DIRECT"]);
            let mut check = Verification::begin(connection("old", 1), entry, false, 100, &state);
            let mut new = connection("new", 110);
            new.chains = vec!["DIRECT".into()];
            if is_set {
                new.rule = "RuleSet".into();
                new.rule_payload = "sites".into();
            }
            Arc::make_mut(&mut state.activity).connections = Arc::new(vec![new]);
            check.observe(&state);
            let (_, origin, verdict) = check.result().unwrap();
            assert_eq!(verdict, Verdict::Different);
            if is_set {
                assert_eq!(origin.unwrap().source, Source::Base);
            }
        }
    }
}
