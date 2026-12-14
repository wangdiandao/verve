//! Trial run of a single override stage: runs the pipeline up to that stage, applies the
//! stage to the configuration as it stands at that point, and summarizes what changed per
//! top-level key.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{CompileDiagnostic, StageLog};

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

/// Compares two top-level mappings.
pub(crate) fn top_level_changes(
    before: &Map<String, Value>,
    after: &Map<String, Value>,
) -> Vec<KeyChange> {
    let mut changes = Vec::new();
    for (key, new) in after {
        match before.get(key) {
            Some(old) if old == new => {}
            Some(old) => changes.push(KeyChange {
                key: key.clone(),
                kind: KeyChangeKind::Changed,
                before: Some(shape(old)),
                after: Some(shape(new)),
                delta: delta(old, new),
            }),
            None => changes.push(KeyChange {
                key: key.clone(),
                kind: KeyChangeKind::Added,
                before: None,
                after: Some(shape(new)),
                delta: None,
            }),
        }
    }
    for (key, old) in before {
        if !after.contains_key(key) {
            changes.push(KeyChange {
                key: key.clone(),
                kind: KeyChangeKind::Removed,
                before: Some(shape(old)),
                after: None,
                delta: None,
            });
        }
    }
    changes
}

fn shape(value: &Value) -> ValueShape {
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

fn canonical_json(value: &Value) -> String {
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
        let changes = top_level_changes(&before, &after);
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
        let changes = top_level_changes(&before, &reordered);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].delta, Some(ItemDelta::default()));
    }
}
