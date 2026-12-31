//! Static comparisons of a proposed addition against the ordered routing overrides.
use crate::{ConfigError, QuickRule, SyncableConfig};
mod condition;
mod index;
/// Maximum number of entries indexed from one local or cached rule set.
pub const MAX_INDEX_ENTRIES: usize = 65_536;
mod inline;
use condition::Condition;
use std::collections::HashSet;

/// Whether a complete logical rule is within the supported preview grammar and limits.
pub fn supports_logical_rule(rule: &str) -> bool {
    matches!(rule.split_once(','), Some(("AND" | "OR" | "NOT", _)))
        && Condition::parse(rule).is_some()
}

/// Effect of adding the rule in its own scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Addition {
    Insert,
    Resume,
    Existing,
}

/// Origin of a compared rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Profile,
    Global,
    Fragment(String),
    Base,
}

/// Relationship to the candidate in the proposed order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    /// The same normalized rule occurs in another scope.
    Duplicate,
    /// Both conditions are equal but the policy differs.
    Conflict,
    /// An earlier rule covers the entire candidate.
    Blocked,
    /// The candidate covers an entire later rule.
    Shadows,
    /// An earlier rule retains a narrower exception.
    Exception,
    /// Some logical alternatives are covered and others are disjoint.
    Partial,
}

/// One comparison in the preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub source: Source,
    pub rule: String,
    /// One-based priority after adding. None for a deduplicated later copy.
    pub position: Option<usize>,
    pub relation: Relation,
    /// Zero-based offset in the committed list before the proposed addition.
    pub compiled_index: Option<usize>,
    /// Stable identifier for an editable quick rule.
    pub quick_id: Option<String>,
}

/// A preview never modifies settings or contacts the kernel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub addition: Addition,
    /// None if an earlier copy wins deduplication.
    pub position: Option<usize>,
    pub findings: Vec<Finding>,
    /// Additional matches beyond the displayed examples.
    pub remaining: usize,
    /// Zero-based page when browsing in rule order, or None for the priority summary.
    pub page: Option<usize>,
    /// True when the committed rule prefix was verified for this profile.
    pub base_checked: bool,
}

/// Ordered rules from the last committed configuration. No YAML credentials are retained.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct CompiledRules {
    pub profile_id: String,
    pub rules: Vec<String>,
    providers: std::collections::BTreeMap<String, std::sync::Arc<Vec<String>>>,
    indexes: std::collections::BTreeMap<String, std::sync::Arc<index::Index>>,
}

impl CompiledRules {
    /// Construct a snapshot from ordered rules without provider metadata.
    pub fn new(profile_id: &str, rules: Vec<String>) -> Self {
        Self {
            profile_id: profile_id.into(),
            rules,
            ..Self::default()
        }
    }
}

impl std::fmt::Debug for CompiledRules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledRules")
            .field("count", &self.rules.len())
            .finish_non_exhaustive()
    }
}

impl SyncableConfig {
    /// Simulate Add for a scoped rule, or a global rule under the active profile.
    pub fn preview_quick_rule(
        &self,
        scope: Option<&str>,
        raw: &str,
    ) -> Result<Preview, ConfigError> {
        self.preview_with_compiled_rules(scope, raw, None)
    }

    /// Compare against the post-override YAML only if it belongs to the selected profile.
    pub fn preview_with_compiled_rules(
        &self,
        scope: Option<&str>,
        raw: &str,
        compiled: Option<&CompiledRules>,
    ) -> Result<Preview, ConfigError> {
        self.preview_rule_page(scope, raw, compiled, None)
    }

    /// Browse ordered matches without materializing the entire result set.
    pub fn preview_rule_page(
        &self,
        scope: Option<&str>,
        raw: &str,
        compiled: Option<&CompiledRules>,
        page: Option<usize>,
    ) -> Result<Preview, ConfigError> {
        let mut skip = page.unwrap_or_default().saturating_mul(3);
        let normalized = QuickRule::normalize(raw)?;
        let profile = scope.or(self.active_profile_id.as_deref());
        let existing = self.quick_rules.iter().find(|entry| {
            entry.profile_id.as_deref() == scope && entry.rule.eq_ignore_ascii_case(&normalized)
        });
        let addition = match existing {
            Some(entry) if entry.enabled => Addition::Existing,
            Some(_) => Addition::Resume,
            None => Addition::Insert,
        };
        let rule = existing.map_or(normalized.as_str(), |entry| entry.rule.as_str());

        let quick = self
            .ordered_quick_rules(profile, Some((scope, rule)))
            .map(|(owner, text)| (owner, None, text));
        let fragments = profile
            .into_iter()
            .flat_map(|id| self.rule_library.fragment_rules(id))
            .map(|(name, text)| (None, Some(name), text));
        let base = compiled
            .filter(|active| Some(active.profile_id.as_str()) == profile)
            .and_then(|active| {
                let prefix = self.rule_library.resolve(self, &active.profile_id);
                Some((active, active.rules.strip_prefix(prefix.as_slice())?))
            });
        let compiled = base.map(|(active, _)| active);
        let candidate = Condition::parse_with_sets(rule, compiled);
        let mut result = Preview {
            base_checked: base.is_some(),
            addition,
            position: None,
            findings: vec![],
            remaining: 0,
            page,
        };
        let mut seen = HashSet::new();
        let mut before = true;
        let mut blocked = false;
        let overrides = quick.chain(fragments).map(|item| (None, item));
        let yaml = base
            .map(|(_, tail)| tail)
            .unwrap_or_default()
            .iter()
            .enumerate()
            .take_while(|(_, text)| {
                let kind = text.split(',').next().unwrap_or_default().trim();
                !kind.eq_ignore_ascii_case("MATCH") && !kind.eq_ignore_ascii_case("FINAL")
            })
            .map(|(index, text)| (Some(index), (None, None, text.as_str())));
        for (base_index, (owner, fragment, text)) in overrides.chain(yaml) {
            let same = if base_index.is_some() {
                text == rule
            } else {
                text.eq_ignore_ascii_case(rule)
            };
            let first = base_index.is_some() || seen.insert(text.to_ascii_lowercase());
            let position = first.then_some(seen.len() + base_index.map_or(0, |i| i + 1));
            if base_index.is_none() && same && fragment.is_none() && owner == scope {
                result.position = position;
                before = false;
                if blocked {
                    break;
                }
                continue;
            }
            if !first && !same {
                continue;
            }
            let relation = if same {
                Relation::Duplicate
            } else if let Some(indexed) =
                compiled.and_then(|s| index::compare(s, rule, text, before))
            {
                let Some(relation) = indexed else {
                    continue;
                };
                relation
            } else if let Some(a) = &candidate
                && let Some(b) = a.comparison(text, compiled)
            {
                let wider = a.covers(&b);
                let narrower = b.covers(a);
                if wider && narrower {
                    if a.policy == b.policy {
                        Relation::Duplicate
                    } else {
                        Relation::Conflict
                    }
                } else if before && narrower {
                    Relation::Blocked
                } else if before && wider {
                    Relation::Exception
                } else if !before && wider {
                    Relation::Shadows
                } else if a.overlaps_branches(&b) {
                    Relation::Partial
                } else {
                    continue;
                }
            } else {
                continue;
            };
            let blocker = before && !matches!(relation, Relation::Exception | Relation::Partial);
            if blocked {
                continue;
            }
            blocked = blocker;
            if skip > 0 {
                skip -= 1;
                continue;
            }
            if result.findings.len() == 3 {
                result.remaining += 1;
                if page.is_some() {
                    continue;
                }
                // A large set of covered rules must not bury a conflicting policy.
                if blocker {
                    result.findings.pop();
                } else if matches!(relation, Relation::Conflict | Relation::Duplicate)
                    && let Some(index) = result.findings.iter().rposition(|hit| {
                        hit.relation != Relation::Conflict
                            && (relation == Relation::Conflict
                                || hit.relation != Relation::Duplicate)
                    })
                {
                    result.findings.remove(index);
                } else {
                    continue;
                }
            }
            let source = if base_index.is_some() {
                Source::Base
            } else {
                match (owner, fragment) {
                    (_, Some(name)) => Source::Fragment(name.to_owned()),
                    (Some(_), _) => Source::Profile,
                    _ => Source::Global,
                }
            };
            let compiled_index = base.and_then(|(active, tail)| {
                let prefix = active.rules.len() - tail.len();
                match base_index {
                    Some(index) => Some(prefix + index),
                    None => active.rules[..prefix].iter().position(|s| s == text),
                }
            });
            let quick_id = matches!(source, Source::Profile | Source::Global)
                .then(|| {
                    self.quick_rules
                        .iter()
                        .find(|q| q.enabled && q.profile_id.as_deref() == owner && q.rule == text)
                        .map(|q| q.id.clone())
                })
                .flatten();
            result.findings.push(Finding {
                compiled_index,
                quick_id,
                source,
                rule: text.to_owned(),
                position,
                relation,
            });
        }
        Ok(result)
    }
}

/// Evidence for a unique kernel-reported predicate in the committed rule list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleOrigin {
    /// One-based position in active.yaml.
    pub position: usize,
    /// Verified source of the rule.
    pub source: Source,
    /// Configured target, independent of the live outbound chain.
    pub policy: String,
}

fn predicate(line: &str) -> Option<(&str, &str, &str)> {
    let (kind, rest) = line.split_once(',')?;
    if matches!(kind, "MATCH" | "FINAL") {
        return Some(("MATCH", "", rest));
    }
    let (payload, policy) = rest
        .strip_suffix(",no-resolve")
        .unwrap_or(rest)
        .rsplit_once(',')?;
    Some((kind, payload, policy))
}

impl CompiledRules {
    /// Match kernel type and payload only when the committed prefix and predicate are unambiguous.
    pub fn origin(&self, config: &SyncableConfig, kind: &str, payload: &str) -> Option<RuleOrigin> {
        let kind = kind.trim().replace('-', "").to_ascii_uppercase();
        let mut hits = self.rules.iter().enumerate().filter_map(|(i, line)| {
            let (ty, value, policy) = predicate(line)?;
            let same_kind = ty
                .bytes()
                .filter(|b| *b != b'-')
                .map(|b| b.to_ascii_uppercase())
                .eq(kind.bytes());
            let same_value = if matches!(ty, "DOMAIN" | "DOMAIN-SUFFIX" | "DOMAIN-KEYWORD") {
                value.eq_ignore_ascii_case(payload.trim())
            } else {
                value == payload.trim()
            };
            (same_kind && same_value).then_some((i, line, policy))
        });
        let (i, line, policy) = hits.next()?;
        if hits.next().is_some() || policy.is_empty() {
            return None;
        }
        let prefix = config.rule_library.resolve(config, &self.profile_id);
        if !self.rules.starts_with(&prefix) {
            return None;
        }
        let source = if i >= prefix.len() {
            Source::Base
        } else if let Some((scope, _)) = config
            .ordered_quick_rules(Some(&self.profile_id), None)
            .find(|(_, s)| s == line)
        {
            if scope.is_some() {
                Source::Profile
            } else {
                Source::Global
            }
        } else {
            let (name, _) = config
                .rule_library
                .fragment_rules(&self.profile_id)
                .find(|(_, s)| s == line)?;
            Source::Fragment(name.into())
        };
        Some(RuleOrigin {
            position: i + 1,
            source,
            policy: policy.into(),
        })
    }
}
