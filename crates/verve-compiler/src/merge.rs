use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::CompileDiagnostic;

/// Built-in outbounds that may be referenced without being declared in `proxies`.
pub(crate) const BUILTIN_OUTBOUNDS: [&str; 6] = [
    "DIRECT",
    "REJECT",
    "REJECT-DROP",
    "PASS",
    "PASS-RULE",
    "COMPATIBLE",
];

/// Top-level sequences that accept `prepend` / `append` / `delete` sequence patches.
const SEQ_TARGETS: [SeqTarget; 3] = [SeqTarget::Rules, SeqTarget::Proxies, SeqTarget::Groups];

/// Sequence patch operations in the order their lists are stored in [`SeqPatch`].
const SEQ_OPS: [&str; 3] = ["prepend", "append", "delete"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeqTarget {
    Rules,
    Proxies,
    Groups,
}

impl SeqTarget {
    const fn key(self) -> &'static str {
        match self {
            Self::Rules => "rules",
            Self::Proxies => "proxies",
            Self::Groups => "proxy-groups",
        }
    }
}

/// `prepend` / `append` / `delete` lists collected for one [`SeqTarget`].
#[derive(Debug, Default)]
struct SeqPatch {
    prepend: Vec<Value>,
    append: Vec<Value>,
    delete: Vec<Value>,
}

impl SeqPatch {
    fn is_empty(&self) -> bool {
        self.prepend.is_empty() && self.append.is_empty() && self.delete.is_empty()
    }

    fn list_mut(&mut self, op: &str) -> &mut Vec<Value> {
        match op {
            "prepend" => &mut self.prepend,
            "append" => &mut self.append,
            _ => &mut self.delete,
        }
    }
}

/// Result of applying one non-empty Merge YAML overlay.
#[derive(Debug, Default)]
pub(crate) struct MergeOutcome {
    /// Non-fatal notes (unmatched or malformed `delete` entries).
    pub warnings: Vec<String>,
}

/// Parses a YAML string into a JSON object (`serde_json::Map`).
///
/// When `allow_empty` is `true`, whitespace-only or YAML `null` documents yield `Ok(None)`.
pub(crate) fn parse_yaml_object(
    raw: &str,
    stage: &str,
    allow_empty: bool,
) -> Result<Option<Map<String, Value>>, CompileDiagnostic> {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    if allow_empty && raw.trim().is_empty() {
        return Ok(None);
    }

    let mut yaml_val: serde_yaml_ng::Value = serde_yaml_ng::from_str(raw).map_err(|err| {
        let loc = err.location();
        CompileDiagnostic {
            stage: stage.to_owned(),
            line: loc.as_ref().map(|l| l.line()),
            column: loc.as_ref().map(|l| l.column()),
            message: err.to_string(),
        }
    })?;

    if allow_empty && matches!(yaml_val, serde_yaml_ng::Value::Null) {
        return Ok(None);
    }

    yaml_val.apply_merge().map_err(|err| {
        let loc = err.location();
        CompileDiagnostic {
            stage: stage.to_owned(),
            line: loc.as_ref().map(|l| l.line()),
            column: loc.as_ref().map(|l| l.column()),
            message: format!("failed to expand YAML merge keys: {err}"),
        }
    })?;

    let json_val = yaml_value_to_json(yaml_val, stage)?;
    match json_val {
        Value::Object(map) => Ok(Some(map)),
        other => Err(CompileDiagnostic {
            stage: stage.to_owned(),
            line: None,
            column: None,
            message: format!(
                "expected YAML root to be a mapping, found {}",
                json_kind_name(&other)
            ),
        }),
    }
}

/// Applies declarative Merge YAML onto `doc`.
///
/// Plain keys are deep-merged (mappings recurse, everything else replaces). The three
/// top-level sequences `rules`, `proxies`, and `proxy-groups` additionally accept sequence
/// patches, either as flat keys (`prepend-rules`, `append-rules`, `delete-rules`, and the
/// same for `-proxies` / `-proxy-groups`) or as a nested mapping
/// (`rules: { prepend: [...], append: [...], delete: [...] }`). Patches run after the deep
/// merge in the order `delete`, `prepend`, `append`; deleting a proxy or group also removes
/// it from every `proxy-groups[].proxies` list.
///
/// Returns `Ok(None)` when the overlay is empty.
pub(crate) fn apply_merge_yaml(
    doc: &mut Value,
    merge_yaml: &str,
    stage: &str,
) -> Result<Option<MergeOutcome>, CompileDiagnostic> {
    let Some(mut overlay_map) = parse_yaml_object(merge_yaml, stage, true)? else {
        return Ok(None);
    };

    let mut patches = Vec::new();
    for target in SEQ_TARGETS {
        let patch = take_seq_patch(&mut overlay_map, target, stage)?;
        if !patch.is_empty() {
            patches.push((target, patch));
        }
    }

    deep_merge_value(doc, Value::Object(overlay_map));

    let root_map = doc.as_object_mut().ok_or_else(|| CompileDiagnostic {
        stage: stage.to_owned(),
        line: None,
        column: None,
        message: "compiled document root must remain a mapping".into(),
    })?;

    let mut outcome = MergeOutcome::default();
    for (target, patch) in patches {
        apply_seq_patch(root_map, target, patch, stage, &mut outcome.warnings)?;
    }

    Ok(Some(outcome))
}

/// Removes the flat (`prepend-rules`, ...) and nested (`rules: {prepend: ...}`) directive
/// keys for `target` from `overlay` and returns the combined patch (flat entries first).
fn take_seq_patch(
    overlay: &mut Map<String, Value>,
    target: SeqTarget,
    stage: &str,
) -> Result<SeqPatch, CompileDiagnostic> {
    let key = target.key();
    let mut patch = SeqPatch::default();
    for op in SEQ_OPS {
        let directive = format!("{op}-{key}");
        if let Some(value) = overlay.remove(&directive) {
            let items = directive_items(&directive, value, stage)?;
            patch.list_mut(op).extend(items);
        }
    }

    let nested = overlay
        .get(key)
        .and_then(Value::as_object)
        .is_some_and(|map| !map.is_empty() && map.keys().all(|k| SEQ_OPS.contains(&k.as_str())));
    if nested && let Some(Value::Object(mut map)) = overlay.remove(key) {
        for op in SEQ_OPS {
            if let Some(value) = map.remove(op) {
                let items = directive_items(&format!("{key}.{op}"), value, stage)?;
                patch.list_mut(op).extend(items);
            }
        }
    }

    Ok(patch)
}

fn directive_items(
    directive: &str,
    value: Value,
    stage: &str,
) -> Result<Vec<Value>, CompileDiagnostic> {
    match value {
        Value::Array(items) => Ok(items),
        Value::Null => Ok(Vec::new()),
        other => Err(CompileDiagnostic {
            stage: stage.to_owned(),
            line: None,
            column: None,
            message: format!(
                "directive `{directive}` must be a YAML sequence, found {}",
                json_kind_name(&other)
            ),
        }),
    }
}

fn apply_seq_patch(
    root_map: &mut Map<String, Value>,
    target: SeqTarget,
    patch: SeqPatch,
    stage: &str,
    warnings: &mut Vec<String>,
) -> Result<(), CompileDiagnostic> {
    let key = target.key();
    if !patch.delete.is_empty() {
        let mut existing = extract_existing_array(root_map, key, stage)?;
        if target == SeqTarget::Rules {
            delete_rules(&mut existing, &patch.delete, key, warnings);
            root_map.insert(key.to_owned(), Value::Array(existing));
        } else {
            let removed = delete_named(&mut existing, &patch.delete, key, warnings);
            root_map.insert(key.to_owned(), Value::Array(existing));
            remove_group_references(root_map, &removed);
        }
    }
    if !patch.prepend.is_empty() {
        prepend_list_items(root_map, key, patch.prepend, stage)?;
    }
    if !patch.append.is_empty() {
        append_list_items(root_map, key, patch.append, stage)?;
    }
    Ok(())
}

/// Canonical rule text used to match `delete` entries (comma-separated segments trimmed).
fn rule_key(rule: &str) -> String {
    rule.split(',').map(str::trim).collect::<Vec<_>>().join(",")
}

/// Returns a proxy / group name, accepting numeric and boolean YAML scalars.
pub(crate) fn scalar_name(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Name of a `proxies` / `proxy-groups` entry.
pub(crate) fn entry_name(entry: &Value) -> Option<String> {
    entry.get("name").and_then(scalar_name)
}

fn delete_rules(
    existing: &mut Vec<Value>,
    delete: &[Value],
    key: &str,
    warnings: &mut Vec<String>,
) {
    let mut wanted = Vec::new();
    for item in delete {
        match item.as_str() {
            Some(rule) => wanted.push(rule_key(rule)),
            None => warnings.push(format!(
                "`delete` for `{key}` ignored a {} entry, expected a rule string",
                json_kind_name(item)
            )),
        }
    }
    let wanted_set: HashSet<&str> = wanted.iter().map(String::as_str).collect();
    let mut matched = HashSet::new();
    existing.retain(|rule| {
        let Some(text) = rule.as_str() else {
            return true;
        };
        let canonical = rule_key(text);
        if wanted_set.contains(canonical.as_str()) {
            matched.insert(canonical);
            false
        } else {
            true
        }
    });
    for rule in &wanted {
        if !matched.contains(rule) {
            warnings.push(format!("`delete` for `{key}`: no rule `{rule}` to remove"));
        }
    }
}

fn delete_named(
    existing: &mut Vec<Value>,
    delete: &[Value],
    key: &str,
    warnings: &mut Vec<String>,
) -> HashSet<String> {
    let mut wanted = Vec::new();
    for item in delete {
        match scalar_name(item).or_else(|| entry_name(item)) {
            Some(name) => wanted.push(name),
            None => warnings.push(format!(
                "`delete` for `{key}` ignored a {} entry, expected a name",
                json_kind_name(item)
            )),
        }
    }
    let wanted_set: HashSet<&str> = wanted.iter().map(String::as_str).collect();
    let mut removed = HashSet::new();
    existing.retain(|entry| match entry_name(entry) {
        Some(name) if wanted_set.contains(name.as_str()) => {
            removed.insert(name);
            false
        }
        _ => true,
    });
    for name in &wanted {
        if !removed.contains(name) {
            warnings.push(format!("`delete` for `{key}`: no entry named `{name}`"));
        }
    }
    removed
}

/// Removes `removed` names from every `proxy-groups[].proxies` list.
fn remove_group_references(root_map: &mut Map<String, Value>, removed: &HashSet<String>) {
    if removed.is_empty() {
        return;
    }
    let Some(Value::Array(groups)) = root_map.get_mut("proxy-groups") else {
        return;
    };
    for group in groups.iter_mut().filter_map(Value::as_object_mut) {
        if let Some(Value::Array(members)) = group.get_mut("proxies") {
            members.retain(|member| scalar_name(member).is_none_or(|n| !removed.contains(&n)));
        }
    }
}

/// Prepends `items` to `root_map[target_key]`, preserving order.
pub(crate) fn prepend_list_items(
    root_map: &mut Map<String, Value>,
    target_key: &str,
    mut items: Vec<Value>,
    stage: &str,
) -> Result<(), CompileDiagnostic> {
    let existing = extract_existing_array(root_map, target_key, stage)?;
    items.extend(existing);
    root_map.insert(target_key.to_owned(), Value::Array(items));
    Ok(())
}

/// Appends `items` to `root_map[target_key]`, preserving order.
pub(crate) fn append_list_items(
    root_map: &mut Map<String, Value>,
    target_key: &str,
    items: Vec<Value>,
    stage: &str,
) -> Result<(), CompileDiagnostic> {
    let mut existing = extract_existing_array(root_map, target_key, stage)?;
    existing.extend(items);
    root_map.insert(target_key.to_owned(), Value::Array(existing));
    Ok(())
}

fn extract_existing_array(
    root_map: &mut Map<String, Value>,
    target_key: &str,
    stage: &str,
) -> Result<Vec<Value>, CompileDiagnostic> {
    match root_map.remove(target_key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(arr)) => Ok(arr),
        Some(other) => Err(CompileDiagnostic {
            stage: stage.to_owned(),
            line: None,
            column: None,
            message: format!(
                "target field `{target_key}` must be a YAML sequence, found {}",
                json_kind_name(&other)
            ),
        }),
    }
}

fn deep_merge_value(target: &mut Value, overlay: Value) {
    match (target, overlay) {
        (Value::Object(target_map), Value::Object(overlay_map)) => {
            for (key, value) in overlay_map {
                if let Some(existing) = target_map.get_mut(&key) {
                    deep_merge_value(existing, value);
                } else {
                    target_map.insert(key, value);
                }
            }
        }
        (slot, replacement) => {
            *slot = replacement;
        }
    }
}

fn yaml_value_to_json(val: serde_yaml_ng::Value, stage: &str) -> Result<Value, CompileDiagnostic> {
    match val {
        serde_yaml_ng::Value::Null => Ok(Value::Null),
        serde_yaml_ng::Value::Bool(b) => Ok(Value::Bool(b)),
        serde_yaml_ng::Value::Number(num) => {
            if let Some(u) = num.as_u64() {
                Ok(Value::Number(u.into()))
            } else if let Some(i) = num.as_i64() {
                Ok(Value::Number(i.into()))
            } else if let Some(f) = num.as_f64() {
                let json_num =
                    serde_json::Number::from_f64(f).ok_or_else(|| CompileDiagnostic {
                        stage: stage.to_owned(),
                        line: None,
                        column: None,
                        message: format!("non-finite YAML floating-point number `{f}`"),
                    })?;
                Ok(Value::Number(json_num))
            } else {
                Err(CompileDiagnostic {
                    stage: stage.to_owned(),
                    line: None,
                    column: None,
                    message: "unsupported YAML number representation".into(),
                })
            }
        }
        serde_yaml_ng::Value::String(s) => Ok(Value::String(s)),
        serde_yaml_ng::Value::Sequence(seq) => {
            let mut out = Vec::with_capacity(seq.len());
            for item in seq {
                out.push(yaml_value_to_json(item, stage)?);
            }
            Ok(Value::Array(out))
        }
        serde_yaml_ng::Value::Mapping(mapping) => {
            let mut out = Map::with_capacity(mapping.len());
            for (raw_key, raw_val) in mapping {
                let key = yaml_key_to_string(raw_key, stage)?;
                let val = yaml_value_to_json(raw_val, stage)?;
                out.insert(key, val);
            }
            Ok(Value::Object(out))
        }
        serde_yaml_ng::Value::Tagged(tagged) => yaml_value_to_json(tagged.value, stage),
    }
}

fn yaml_key_to_string(key: serde_yaml_ng::Value, stage: &str) -> Result<String, CompileDiagnostic> {
    match key {
        serde_yaml_ng::Value::String(s) => Ok(s),
        serde_yaml_ng::Value::Bool(b) => Ok(b.to_string()),
        serde_yaml_ng::Value::Number(n) => Ok(n.to_string()),
        serde_yaml_ng::Value::Null => Ok("null".into()),
        serde_yaml_ng::Value::Tagged(tagged) => yaml_key_to_string(tagged.value, stage),
        other => Err(CompileDiagnostic {
            stage: stage.to_owned(),
            line: None,
            column: None,
            message: format!("YAML mapping key must be a scalar, found {other:?}"),
        }),
    }
}

pub(crate) fn json_kind_name(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "sequence",
        Value::Object(_) => "mapping",
    }
}
