//! Trial run of a single override stage: runs the pipeline up to that stage, applies the
//! stage to the configuration as it stands at that point, and summarizes what changed per
//! top-level key.

use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{CompileDiagnostic, IgnoredFieldChange, StageLog};

/// Result of [`crate::CompilerPipeline::trial_stage`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StageTrial {
    /// Name of the stage that was trial-run (for example `profile-script`).
    pub stage: String,
    /// Console output of the stage, followed by warnings (ignored changes to app-controlled
    /// fields, unmatched deletes).
    pub logs: Vec<StageLog>,
    /// Error raised by the stage itself; `changes` is empty when set.
    pub error: Option<CompileDiagnostic>,
    /// Per top-level key changes, added/changed keys in result order, then removed keys.
    pub changes: Vec<KeyChange>,
    /// Earlier override stages that failed and were skipped while preparing the input.
    pub skipped_before: Vec<CompileDiagnostic>,
    /// Structured app-controlled field edits attempted by this stage that runtime injection will
    /// overwrite.
    #[serde(default)]
    pub ignored_changes: Vec<IgnoredFieldChange>,
}

/// How strongly a trial-run top-level key change is overwritten by app-controlled settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthorityImpact {
    /// No part of this key change is overwritten by app settings.
    #[default]
    None,
    /// Some nested fields under this key are overwritten, while other edits remain effective.
    Partial,
    /// Every change to this key is overwritten by app settings.
    Full,
}

/// How a top-level key changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyChangeKind {
    /// The key did not exist before the stage.
    Added,
    /// The stage removed the key.
    Removed,
    /// The key exists on both sides with different values.
    Changed,
}

/// Change of one top-level key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyChange {
    /// Top-level key.
    pub key: String,
    /// Kind of change.
    pub kind: KeyChangeKind,
    /// Shape before the stage (`None` for added keys).
    pub before: Option<ValueShape>,
    /// Shape after the stage (`None` for removed keys).
    pub after: Option<ValueShape>,
    /// Item counts when both sides are lists or both are mappings.
    pub delta: Option<ItemDelta>,
    /// Whether this top-level key change is unaffected, partially overwritten, or fully
    /// overwritten by app-controlled runtime injection.
    #[serde(default)]
    pub authority_impact: AuthorityImpact,
    /// Dotted protected paths under this key that will be overwritten by app settings.
    #[serde(default)]
    pub ignored_paths: Vec<String>,
}

/// Compact description of a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", tag = "type", content = "value")]
pub enum ValueShape {
    /// Scalar rendered as YAML (`rule`, `7890`, `true`, `null`).
    Scalar(String),
    /// Sequence with this many items.
    List(usize),
    /// Mapping with this many keys.
    Map(usize),
}

/// Item-level difference between two lists or two mappings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ItemDelta {
    /// Items (list values, counted with multiplicity) or keys present only after.
    pub added: usize,
    /// Items or keys present only before.
    pub removed: usize,
    /// Mapping keys present on both sides with different values (always `0` for lists; a
    /// modified list item counts as one removed plus one added).
    pub changed: usize,
}

/// Compares two top-level mappings and annotates each changed key with its [`AuthorityImpact`].
pub(crate) fn top_level_changes(
    before: &Map<String, Value>,
    after: &Map<String, Value>,
    ignored: &[IgnoredFieldChange],
) -> Vec<KeyChange> {
    let mut changes = Vec::new();
    for (key, new) in after {
        match before.get(key) {
            Some(old) if old == new => {}
            Some(old) => {
                let (authority_impact, ignored_paths) =
                    classify_authority_impact(key, Some(old), Some(new), ignored);
                changes.push(KeyChange {
                    key: key.clone(),
                    kind: KeyChangeKind::Changed,
                    before: Some(value_shape(old)),
                    after: Some(value_shape(new)),
                    delta: delta(old, new),
                    authority_impact,
                    ignored_paths,
                });
            }
            None => {
                let (authority_impact, ignored_paths) =
                    classify_authority_impact(key, None, Some(new), ignored);
                changes.push(KeyChange {
                    key: key.clone(),
                    kind: KeyChangeKind::Added,
                    before: None,
                    after: Some(value_shape(new)),
                    delta: None,
                    authority_impact,
                    ignored_paths,
                });
            }
        }
    }
    for (key, old) in before {
        if !after.contains_key(key) {
            let (authority_impact, ignored_paths) =
                classify_authority_impact(key, Some(old), None, ignored);
            changes.push(KeyChange {
                key: key.clone(),
                kind: KeyChangeKind::Removed,
                before: Some(value_shape(old)),
                after: None,
                delta: None,
                authority_impact,
                ignored_paths,
            });
        }
    }
    changes
}

fn classify_authority_impact(
    key: &str,
    before: Option<&Value>,
    after: Option<&Value>,
    ignored: &[IgnoredFieldChange],
) -> (AuthorityImpact, Vec<String>) {
    let matching: Vec<String> = ignored
        .iter()
        .filter(|entry| {
            entry.path == key
                || entry
                    .path
                    .strip_prefix(key)
                    .is_some_and(|rest| rest.starts_with('.'))
        })
        .map(|entry| entry.path.clone())
        .collect();
    if matching.is_empty() {
        return (AuthorityImpact::None, Vec::new());
    }
    if matching.iter().any(|path| path == key) {
        return (AuthorityImpact::Full, matching);
    }

    // Nested mapping key (for example `dns.*`, `tun.*`, `hosts.*`, `sniffer.*`): compare the
    // changed child keys against the ignored child keys to distinguish Partial vs Full impact.
    let mut changed_children = BTreeSet::new();
    match (before, after) {
        (Some(Value::Object(old)), Some(Value::Object(new))) => {
            for (k, v) in new {
                if old.get(k) != Some(v) {
                    changed_children.insert(k.as_str());
                }
            }
            for k in old.keys() {
                if !new.contains_key(k) {
                    changed_children.insert(k.as_str());
                }
            }
        }
        (None, Some(Value::Object(new))) => {
            for k in new.keys() {
                changed_children.insert(k.as_str());
            }
        }
        (Some(Value::Object(old)), None) => {
            for k in old.keys() {
                changed_children.insert(k.as_str());
            }
        }
        _ => return (AuthorityImpact::Full, matching),
    }

    if changed_children.is_empty() {
        return (AuthorityImpact::Full, matching);
    }

    let ignored_children: BTreeSet<&str> = matching
        .iter()
        .filter_map(|path| path.strip_prefix(key)?.strip_prefix('.'))
        .collect();
    let all_ignored = changed_children
        .iter()
        .all(|child| ignored_children.contains(child));
    let impact = if all_ignored {
        AuthorityImpact::Full
    } else {
        AuthorityImpact::Partial
    };
    (impact, matching)
}

pub(crate) fn value_shape(value: &Value) -> ValueShape {
    match value {
        Value::Array(items) => ValueShape::List(items.len()),
        Value::Object(map) => ValueShape::Map(map.len()),
        Value::String(s) => ValueShape::Scalar(s.clone()),
        other => ValueShape::Scalar(other.to_string()),
    }
}

fn delta(before: &Value, after: &Value) -> Option<ItemDelta> {
    match (before, after) {
        (Value::Array(old), Value::Array(new)) => {
            // Multiset comparison keyed by canonical key-sorted JSON text: reordering list
            // items or object keys inside list items is not reported as removed+added.
            let mut counts: HashMap<String, isize> = HashMap::new();
            for item in old {
                *counts.entry(canonical_json(item)).or_default() += 1;
            }
            for item in new {
                *counts.entry(canonical_json(item)).or_default() -= 1;
            }
            let mut out = ItemDelta::default();
            for count in counts.into_values() {
                if count > 0 {
                    out.removed += count.unsigned_abs();
                } else {
                    out.added += count.unsigned_abs();
                }
            }
            Some(out)
        }
        (Value::Object(old), Value::Object(new)) => Some(ItemDelta {
            added: new.keys().filter(|k| !old.contains_key(*k)).count(),
            removed: old.keys().filter(|k| !new.contains_key(*k)).count(),
            changed: new
                .iter()
                .filter(|(k, v)| old.get(*k).is_some_and(|o| o != *v))
                .count(),
        }),
        _ => None,
    }
}

pub(crate) fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical_json(value, &mut out);
    out
}

fn write_canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by_key(|(a, _)| *a);
            out.push('{');
            for (idx, (k, v)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if let Ok(encoded_key) = serde_json::to_string(k) {
                    out.push_str(&encoded_key);
                }
                out.push(':');
                write_canonical_json(v, out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        scalar => {
            out.push_str(&scalar.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn map(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => unreachable!(),
        }
    }

    #[test]
    fn list_and_map_deltas() {
        let before = map(
            json!({"m": {"a": 1, "b": 2, "c": 3}, "l": ["x", "x", "y"], "same": [1], "gone": 1}),
        );
        let after = map(
            json!({"m": {"a": 1, "b": 5, "d": 4}, "l": ["y", "x", "z"], "same": [1], "new": "v"}),
        );
        let changes = top_level_changes(&before, &after, &[]);
        assert_eq!(changes.len(), 4);
        assert_eq!(changes[0].key, "m");
        assert_eq!(
            changes[0].delta,
            Some(ItemDelta {
                added: 1,
                removed: 1,
                changed: 1
            })
        );
        assert_eq!(changes[1].key, "l");
        assert_eq!(
            changes[1].delta,
            Some(ItemDelta {
                added: 1,
                removed: 1,
                changed: 0
            })
        );
        assert_eq!(changes[2].kind, KeyChangeKind::Added);
        assert_eq!(changes[2].after, Some(ValueShape::Scalar("v".into())));
        assert_eq!(changes[3].kind, KeyChangeKind::Removed);
        assert_eq!(changes[3].before, Some(ValueShape::Scalar("1".into())));

        let reordered = map(
            json!({"m": {"a": 1, "b": 2, "c": 3}, "l": ["y", "x", "x"], "same": [1], "gone": 1}),
        );
        let changes = top_level_changes(&before, &reordered, &[]);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].delta, Some(ItemDelta::default()));
    }
}
