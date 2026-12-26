//! Structural comparison only. Never execute external scripts during a scan.
use super::{ClientImportPlan, ClientProfilePlan, ImportClient};
use serde_yaml_ng::Value;
use verve_compiler::{CompileContext, CompilerPipeline, InboundPolicy, RuntimeInjectionConfig};
use verve_config::ProfileSource;

/// Counts and equality, without raw configuration values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoutingCount {
    /// Count in the cached profile.
    pub before: usize,
    /// Count after declarative compilation.
    pub after: usize,
    /// Entries or their order changed.
    pub changed: bool,
}
impl RoutingCount {
    fn compare<T: PartialEq>(before: &[T], after: &[T]) -> Self {
        Self {
            before: before.len(),
            after: after.len(),
            changed: before != after,
        }
    }
}

/// Structural result of applying the converted Merge stages to a single cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingReview {
    /// A remote profile lacks a usable cached document.
    Missing,
    /// Compilation did not produce a document.
    Failed,
    /// Comparison of the source and compiled document.
    Ready {
        /// Explicit proxies.
        nodes: RoutingCount,
        /// Group definitions.
        groups: RoutingCount,
        /// Explicit members and provider references.
        members: RoutingCount,
        /// Ordered rules.
        rules: RoutingCount,
        /// Only the order of otherwise identical rules changed.
        reordered: bool,
        /// At least one declarative stage failed.
        skipped: bool,
        /// A script would be present outside this review.
        scripts: bool,
    },
}

/// Cached variants of one review for the global override switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoutingVariants {
    current: RoutingReview,
    incoming: Option<RoutingReview>,
}

fn list<'a>(doc: &'a Value, key: &str) -> &'a [Value] {
    doc.get(key)
        .and_then(Value::as_sequence)
        .map_or(&[], Vec::as_slice)
}

fn members(doc: &Value) -> Vec<(Option<&Value>, &'static str, &Value)> {
    let mut out = Vec::new();
    for group in list(doc, "proxy-groups") {
        for key in ["proxies", "use"] {
            for member in list(group, key) {
                out.push((group.get("name"), key, member));
            }
        }
    }
    out
}

fn compare(before: &Value, after: &Value, skipped: bool, scripts: bool) -> RoutingReview {
    let (a, b) = (list(before, "rules"), list(after, "rules"));
    let rules = RoutingCount::compare(a, b);
    let reordered = rules.changed && a.len() == b.len() && {
        fn sorted(items: &[Value]) -> Vec<&str> {
            let mut values = items.iter().filter_map(Value::as_str).collect::<Vec<_>>();
            values.sort_unstable();
            values
        }
        let old = sorted(a);
        old.len() == a.len() && old == sorted(b)
    };
    RoutingReview::Ready {
        nodes: RoutingCount::compare(list(before, "proxies"), list(after, "proxies")),
        groups: RoutingCount::compare(list(before, "proxy-groups"), list(after, "proxy-groups")),
        members: RoutingCount::compare(&members(before), &members(after)),
        rules,
        reordered,
        skipped,
        scripts,
    }
}

impl ClientImportPlan {
    /// Get a scan result in original profile order. None for plans built outside the coordinator.
    pub fn routing_review(&self, index: usize, global: bool) -> Option<RoutingReview> {
        let review = self.reviews.get(index)?;
        Some(if global {
            review.incoming.unwrap_or(review.current)
        } else {
            review.current
        })
    }
    pub(crate) fn review_routing(
        &mut self,
        runtime: RuntimeInjectionConfig,
        quick_rules: Vec<String>,
        current: Option<String>,
        current_script: bool,
    ) {
        let compiler = CompilerPipeline::default();
        let incoming =
            if self.client == ImportClient::ClashForWindows && self.global_merge.is_some() {
                None
            } else {
                self.global_merge.as_ref().or(current.as_ref())
            };
        let has_script = current_script || self.global_script.is_some();
        let alternatives = incoming != current.as_ref() || has_script != current_script;
        let run = |profile: &ClientProfilePlan| -> RoutingVariants {
            let unavailable = |current| RoutingVariants {
                current,
                incoming: None,
            };
            let Some(raw) = profile.yaml.as_deref() else {
                return unavailable(RoutingReview::Missing);
            };
            let Ok(before) = serde_yaml_ng::from_str::<Value>(raw) else {
                return unavailable(RoutingReview::Failed);
            };
            let compile = |global: Option<&String>, script: bool| {
                let ctx = CompileContext {
                    profile_name: profile.name.clone(),
                    inbound_policy: match profile.source {
                        ProfileSource::Local => InboundPolicy::Local,
                        ProfileSource::Remote { .. } => InboundPolicy::Remote { approved: None },
                    },
                    profile_merge_yaml: profile.merge_yaml.clone(),
                    global_merge_yaml: global.cloned(),
                    profile_script: None,
                    global_script: None,
                    quick_rules: quick_rules.clone(),
                    runtime: runtime.clone(),
                };
                let report = compiler.compile_report(raw, &ctx);
                let Some(after) = report
                    .yaml
                    .as_deref()
                    .and_then(|yaml| serde_yaml_ng::from_str::<Value>(yaml).ok())
                else {
                    return RoutingReview::Failed;
                };
                compare(
                    &before,
                    &after,
                    !report.skipped.is_empty(),
                    script || profile.script.is_some(),
                )
            };
            RoutingVariants {
                current: compile(current.as_ref(), current_script),
                incoming: alternatives.then(|| compile(incoming, has_script)),
            }
        };
        self.reviews = self.profiles.iter().map(run).collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn equal_counts_do_not_hide_reorders_and_replacements() {
        let a=serde_yaml_ng::from_str("rules: ['DOMAIN,a.test,DIRECT','DOMAIN,b.test,DIRECT','MATCH,REJECT']\nproxy-groups: [{name: Work, proxies: [A], use: [office]}]").unwrap();
        let b=serde_yaml_ng::from_str("rules: ['DOMAIN,b.test,DIRECT','DOMAIN,a.test,DIRECT','MATCH,REJECT']\nproxy-groups: [{name: Work, proxies: [B], use: [office]}]").unwrap();
        let delta = compare(&a, &b, false, false);
        let RoutingReview::Ready {
            rules,
            reordered,
            members,
            ..
        } = delta
        else {
            panic!()
        };
        assert!(reordered && rules.changed && members.changed);
        assert_eq!((members.before, members.after), (2, 2));
        assert!(!format!("{delta:?}").contains("a.test"));
        let c = serde_yaml_ng::from_str(
            "rules: ['DOMAIN,c.test,DIRECT','DOMAIN,b.test,DIRECT','MATCH,REJECT']",
        )
        .unwrap();
        assert!(matches!(
            compare(&a, &c, true, true),
            RoutingReview::Ready {
                reordered: false,
                skipped: true,
                scripts: true,
                ..
            }
        ));
    }
}
