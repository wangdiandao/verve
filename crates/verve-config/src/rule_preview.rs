//! Static comparisons of a proposed addition against the ordered routing overrides.
use crate::{ConfigError, QuickRule, SyncableConfig};
use ipnet::IpNet;
use std::collections::HashSet;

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
}

/// One comparison in the preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub source: Source,
    pub rule: String,
    /// One-based priority after adding. None for a deduplicated later copy.
    pub position: Option<usize>,
    pub relation: Relation,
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
}

impl SyncableConfig {
    /// Simulate Add for a scoped rule, or a global rule under the active profile.
    pub fn preview_quick_rule(
        &self,
        scope: Option<&str>,
        raw: &str,
    ) -> Result<Preview, ConfigError> {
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
        let candidate = Condition::parse(rule);
        let quick = self
            .ordered_quick_rules(profile, Some((scope, rule)))
            .map(|(owner, text)| (owner, None, text));
        let fragments = profile
            .into_iter()
            .flat_map(|id| self.rule_library.fragment_rules(id))
            .map(|(name, text)| (None, Some(name), text));
        let mut result = Preview {
            addition,
            position: None,
            findings: vec![],
            remaining: 0,
        };
        let mut seen = HashSet::new();
        let mut before = true;
        let mut blocked = false;
        for (owner, fragment, text) in quick.chain(fragments) {
            let same = text.eq_ignore_ascii_case(rule);
            let first = seen.insert(text.to_ascii_lowercase());
            let position = first.then_some(seen.len());
            if same && fragment.is_none() && owner == scope {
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
            } else if let (Some(a), Some(b)) = (&candidate, Condition::parse(text)) {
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
                } else {
                    continue;
                }
            } else {
                continue;
            };
            let blocker = before && relation != Relation::Exception;
            if blocked {
                continue;
            }
            blocked = blocker;
            if result.findings.len() == 3 {
                result.remaining += 1;
                // A large set of covered rules must not bury a conflicting policy.
                if blocker {
                    result.findings.pop();
                } else if relation == Relation::Conflict
                    && let Some(index) = result
                        .findings
                        .iter()
                        .rposition(|hit| hit.relation != Relation::Conflict)
                {
                    result.findings.remove(index);
                } else {
                    continue;
                }
            }
            let source = match (owner, fragment) {
                (_, Some(name)) => Source::Fragment(name.to_owned()),
                (Some(_), _) => Source::Profile,
                _ => Source::Global,
            };
            result.findings.push(Finding {
                source,
                rule: text.to_owned(),
                position,
                relation,
            });
        }
        Ok(result)
    }
}

struct Condition<'a> {
    kind: &'a str,
    payload: &'a str,
    policy: &'a str,
    no_resolve: bool,
    network: Option<IpNet>,
}

impl<'a> Condition<'a> {
    fn parse(rule: &'a str) -> Option<Self> {
        let mut fields = rule.split(',');
        let (kind, payload, policy) = (fields.next()?, fields.next()?, fields.next()?);
        let no_resolve = match fields.next() {
            None => false,
            Some("no-resolve") if fields.next().is_none() => true,
            _ => return None,
        };
        let network = match kind {
            "IP-CIDR" | "IP-CIDR6" => Some(payload.parse().ok()?),
            "DOMAIN" | "DOMAIN-SUFFIX" | "DOMAIN-KEYWORD"
                if payload.is_ascii()
                    && !payload.contains(['*', '+'])
                    && !payload.starts_with('.') =>
            {
                None
            }
            "PROCESS-NAME" | "PROCESS-PATH" | "GEOIP" | "GEOSITE" => None,
            _ => return None,
        };
        Some(Self {
            kind,
            payload,
            policy,
            no_resolve,
            network,
        })
    }

    fn covers(&self, other: &Self) -> bool {
        if self.no_resolve != other.no_resolve {
            return false;
        }
        if let (Some(a), Some(b)) = (self.network, other.network) {
            return a.contains(&b);
        }
        let (a, b) = (self.payload, other.payload);
        match (self.kind, other.kind) {
            ("DOMAIN-SUFFIX", "DOMAIN" | "DOMAIN-SUFFIX") => {
                b.eq_ignore_ascii_case(a)
                    || (b.len() > a.len()
                        && b.as_bytes()[b.len() - a.len() - 1] == b'.'
                        && b[b.len() - a.len()..].eq_ignore_ascii_case(a))
            }
            ("DOMAIN-KEYWORD", "DOMAIN" | "DOMAIN-SUFFIX" | "DOMAIN-KEYWORD") => {
                b.to_ascii_lowercase().contains(&a.to_ascii_lowercase())
            }
            ("DOMAIN", "DOMAIN") => a.eq_ignore_ascii_case(b),
            _ => self.kind == other.kind && a == b,
        }
    }
}
