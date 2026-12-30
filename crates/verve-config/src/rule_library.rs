//! Ordered references to reusable sets of routing rules.
use crate::{ConfigError, ProfileEntry, QuickRule, SyncableConfig};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// A named block of non-terminal routing rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleFragment {
    /// User-visible label.
    pub name: String,
    /// Rules in match order.
    pub rules: Vec<String>,
}

/// One profile's link to a shared fragment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FragmentRef {
    /// Stable key in the library.
    pub id: String,
    /// A paused reference retains its position.
    pub enabled: bool,
}

/// Shared rules and per-profile priorities.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleLibrary {
    /// Fragments keyed by stable identifier.
    pub fragments: BTreeMap<String, RuleFragment>,
    /// Ordered references keyed by profile identifier.
    pub profiles: BTreeMap<String, Vec<FragmentRef>>,
}

impl RuleLibrary {
    /// Whether the optional settings field can be omitted.
    pub fn is_empty(&self) -> bool {
        self.fragments.is_empty() && self.profiles.is_empty()
    }

    /// Validate every binding, including paused ones, and normalize rule text.
    pub fn normalize(&mut self, profiles: &[ProfileEntry]) -> Result<(), ConfigError> {
        let invalid = |value: &str, reason: &str| ConfigError::InvalidField {
            field: "rule_library",
            value: value.to_owned(),
            reason: reason.to_owned(),
        };
        for (id, fragment) in &mut self.fragments {
            fragment.name = fragment.name.trim().to_owned();
            if id.trim().is_empty()
                || id.trim() != id
                || fragment.name.is_empty()
                || fragment.rules.is_empty()
            {
                return Err(invalid(id, "missing fragment id, name or rules"));
            }
            for rule in &mut fragment.rules {
                *rule = QuickRule::normalize(rule)?;
            }
        }
        self.profiles.retain(|_, refs| !refs.is_empty());
        for (profile, refs) in &self.profiles {
            if !profiles.iter().any(|p| &p.id == profile) {
                return Err(invalid(profile, "unknown profile"));
            }
            let mut seen = HashSet::new();
            for link in refs {
                if !self.fragments.contains_key(&link.id) || !seen.insert(&link.id) {
                    return Err(invalid(&link.id, "unknown or duplicate fragment"));
                }
            }
        }
        Ok(())
    }

    /// Resolve a profile against this library, retaining quick-rule precedence.
    pub fn resolve(&self, config: &SyncableConfig, profile: &str) -> Vec<String> {
        let mut seen = HashSet::new();
        config
            .ordered_quick_rules(Some(profile), None)
            .map(|(_, rule)| rule)
            .chain(self.fragment_rules(profile).map(|(_, rule)| rule))
            .filter(|rule| seen.insert(rule.to_ascii_lowercase()))
            .map(str::to_owned)
            .collect()
    }

    pub(crate) fn fragment_rules<'a>(
        &'a self,
        profile: &str,
    ) -> impl Iterator<Item = (&'a str, &'a str)> {
        self.profiles
            .get(profile)
            .into_iter()
            .flatten()
            .filter(|link| link.enabled)
            .filter_map(|link| self.fragments.get(&link.id))
            .flat_map(|fragment| {
                fragment
                    .rules
                    .iter()
                    .map(|rule| (fragment.name.as_str(), rule.as_str()))
            })
    }
}
