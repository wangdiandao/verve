use super::SyncableConfig;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

/// A persistent routing override. Order is significant within each scope.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickRule {
    /// Persistent identifier independent of ordering and enabled state.
    #[serde(default)]
    pub id: String,
    /// User annotation, excluded from routing and diagnostics.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// Normalized Mihomo rule.
    pub rule: String,
    /// Owning profile, or all profiles when absent.
    pub profile_id: Option<String>,
    /// Disabled rules retain their position.
    pub enabled: bool,
}

impl std::fmt::Debug for QuickRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuickRule")
            .field("id", &self.id)
            .field("profile_id", &self.profile_id)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

impl From<&str> for QuickRule {
    fn from(rule: &str) -> Self {
        Self {
            id: format!("{:032x}", rand::random::<u128>()),
            note: String::new(),
            rule: rule.to_owned(),
            profile_id: None,
            enabled: true,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct StoredRules {
    quick_rules: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    quick_rule_metadata: BTreeMap<String, GlobalMetadata>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    additional_quick_rules: Vec<PositionedRule>,
}

#[derive(Serialize, Deserialize)]
struct PositionedRule {
    position: usize,
    #[serde(flatten)]
    entry: QuickRule,
}

#[derive(Default, Serialize, Deserialize)]
struct GlobalMetadata {
    id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    note: String,
}

// Key global metadata by rule content so manual list reordering cannot transfer notes.
fn legacy_id(scope: Option<&str>, rule: &str) -> String {
    let mut hash = Sha256::new();
    if let Some(profile) = scope {
        hash.update((profile.len() as u64).to_be_bytes());
        hash.update(profile.as_bytes());
    }
    hash.update(rule.to_ascii_lowercase());
    let digest = hash.finalize();
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    format!("{:032x}", u128::from_be_bytes(bytes))
}

pub(super) fn serialize<S: serde::Serializer>(
    rules: &[QuickRule],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut stored = StoredRules::default();
    for (position, entry) in rules.iter().enumerate() {
        if entry.enabled && entry.profile_id.is_none() {
            stored.quick_rules.push(entry.rule.clone());
            stored.quick_rule_metadata.insert(
                legacy_id(None, &entry.rule),
                GlobalMetadata {
                    id: entry.id.clone(),
                    note: entry.note.clone(),
                },
            );
        } else {
            stored.additional_quick_rules.push(PositionedRule {
                position,
                entry: entry.clone(),
            });
        }
    }
    stored.serialize(serializer)
}

pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<QuickRule>, D::Error> {
    let StoredRules {
        quick_rules,
        mut quick_rule_metadata,
        mut additional_quick_rules,
    } = StoredRules::deserialize(deserializer)?;
    additional_quick_rules.sort_by_key(|entry| entry.position);
    let mut entries = Vec::with_capacity(quick_rules.len() + additional_quick_rules.len());
    let mut globals = quick_rules.into_iter().map(|rule| {
        let normalized = QuickRule::normalize(&rule).unwrap_or_else(|_| rule.clone());
        let metadata = quick_rule_metadata
            .remove(&legacy_id(None, &normalized))
            .unwrap_or_default();
        QuickRule {
            id: metadata.id,
            note: metadata.note,
            rule,
            profile_id: None,
            enabled: true,
        }
    });
    for positioned in additional_quick_rules {
        let gap = positioned.position.saturating_sub(entries.len());
        entries.extend(globals.by_ref().take(gap));
        entries.push(positioned.entry);
    }
    entries.extend(globals);
    Ok(entries)
}

impl QuickRule {
    /// Normalize a single-line annotation. Validation errors omit private note text.
    pub fn normalize_note(note: &str) -> Result<String, crate::ConfigError> {
        if note.contains(char::is_control)
            || note.contains(['\u{2028}', '\u{2029}'])
            || note.trim().chars().count() > 120
        {
            return Err(crate::ConfigError::InvalidField {
                field: "quick_rule_note",
                value: String::new(),
                reason: "expected a single line of up to 120 characters".into(),
            });
        }
        Ok(note.trim().to_owned())
    }

    pub(super) fn normalize_metadata(
        &mut self,
        ids: &mut HashSet<String>,
    ) -> Result<(), crate::ConfigError> {
        if self.id.is_empty() {
            self.id = legacy_id(self.profile_id.as_deref(), &self.rule);
        }
        if self.id.len() != 32
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || !ids.insert(self.id.clone())
        {
            return Err(crate::ConfigError::InvalidField {
                field: "quick_rule_id",
                value: String::new(),
                reason: "expected a unique 32-digit lowercase hex identifier".into(),
            });
        }
        self.note = Self::normalize_note(&self.note)?;
        Ok(())
    }

    /// Validate a persistent rule before compilation or import.
    pub fn normalize(raw_rule: &str) -> Result<String, crate::ConfigError> {
        use crate::ConfigError;
        let trimmed = raw_rule.trim();
        if trimmed.is_empty() {
            return Err(ConfigError::InvalidField {
                field: "quick_rules",
                value: raw_rule.to_owned(),
                reason: "quick rule must not be empty".into(),
            });
        }
        if trimmed.contains(['\r', '\n']) {
            return Err(ConfigError::InvalidField {
                field: "quick_rules",
                value: raw_rule.to_owned(),
                reason: "quick rule must be a single line".into(),
            });
        }
        let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
        if parts.len() < 2 || parts.iter().any(|part| part.is_empty()) {
            return Err(ConfigError::InvalidField {
                field: "quick_rules",
                value: raw_rule.to_owned(),
                reason: "quick rule must contain at least 2 non-empty comma-separated parts".into(),
            });
        }
        let rule_type = parts[0].to_ascii_uppercase();
        if matches!(rule_type.as_str(), "MATCH" | "FINAL") {
            return Err(ConfigError::InvalidField {
                    field: "quick_rules",
                    value: raw_rule.to_owned(),
                    reason: "MATCH/FINAL rules are not allowed in quick_rules because they short-circuit all subsequent rules".into(),
                });
        }
        let mut rebuilt = Vec::with_capacity(parts.len());
        rebuilt.push(rule_type);
        for part in &parts[1..] {
            rebuilt.push((*part).to_owned());
        }
        Ok(rebuilt.join(","))
    }
}

impl SyncableConfig {
    /// Enabled profile overrides precede global ones, with first match winning.
    pub fn effective_quick_rules(&self, profile_id: Option<&str>) -> Vec<String> {
        let mut seen = HashSet::new();
        self.ordered_quick_rules(profile_id, None)
            .map(|(_, rule)| rule)
            .filter(|rule| seen.insert(rule.to_ascii_lowercase()))
            .map(str::to_owned)
            .collect()
    }

    // An add prepends a new rule, but re-enables an existing entry in place.
    pub(crate) fn ordered_quick_rules<'a>(
        &'a self,
        profile: Option<&'a str>,
        proposal: Option<(Option<&'a str>, &'a str)>,
    ) -> impl Iterator<Item = (Option<&'a str>, &'a str)> {
        profile
            .map(Some)
            .into_iter()
            .chain([None])
            .flat_map(move |scope| {
                let entries = self
                    .quick_rules
                    .iter()
                    .filter(move |entry| entry.profile_id.as_deref() == scope);
                let candidate = proposal
                    .filter(|(target, _)| *target == scope)
                    .map(|(_, rule)| rule);
                let insert = candidate.filter(|rule| {
                    !entries
                        .clone()
                        .any(|entry| entry.rule.eq_ignore_ascii_case(rule))
                });
                insert
                    .into_iter()
                    .chain(
                        entries
                            .filter(move |entry| {
                                entry.enabled
                                    || candidate
                                        .is_some_and(|rule| entry.rule.eq_ignore_ascii_case(rule))
                            })
                            .map(|entry| entry.rule.as_str()),
                    )
                    .map(move |rule| (scope, rule))
            })
    }
}
