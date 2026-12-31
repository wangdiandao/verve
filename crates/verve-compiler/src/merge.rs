use std::collections::HashSet;
use std::fmt;

use serde::de::{DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor};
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

/// Maximum number of YAML nodes materialized during alias / merge expansion.
const MAX_YAML_NODES: usize = 200_000;

/// Maximum cumulative scalar string bytes materialized during YAML parsing / expansion (32 MiB).
const MAX_YAML_BYTES: usize = 32 * 1024 * 1024;

/// Maximum nesting depth allowed in YAML documents.
const MAX_YAML_DEPTH: usize = 128;

/// Top-level sequences that accept `prepend` / `append` / `delete` sequence patches.
const SEQ_TARGETS: [SeqTarget; 5] = [
    SeqTarget::Rules,
    SeqTarget::Proxies,
    SeqTarget::Groups,
    SeqTarget::Listeners,
    SeqTarget::Tunnels,
];

/// Sequence patch operations in the order their lists are stored in [`SeqPatch`].
const SEQ_OPS: [&str; 3] = ["prepend", "append", "delete"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeqTarget {
    Rules,
    Proxies,
    Groups,
    Listeners,
    Tunnels,
}

impl SeqTarget {
    const fn key(self) -> &'static str {
        match self {
            Self::Rules => "rules",
            Self::Proxies => "proxies",
            Self::Groups => "proxy-groups",
            Self::Listeners => "listeners",
            Self::Tunnels => "tunnels",
        }
    }

    const fn is_named(self) -> bool {
        matches!(self, Self::Proxies | Self::Groups | Self::Listeners)
    }

    const fn is_outbound(self) -> bool {
        matches!(self, Self::Proxies | Self::Groups)
    }
}

/// `prepend` / `append` / `delete` lists collected for one [`SeqTarget`] or `sub-rules` entry.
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
    /// Non-fatal notes (unmatched or malformed `delete` entries, YAML coercion notices).
    pub warnings: Vec<String>,
}

pub(crate) struct YamlBudget {
    nodes: usize,
    bytes: usize,
    depth: usize,
    warnings: Vec<String>,
    warned_null_key: bool,
    warned_non_finite: bool,
}

impl YamlBudget {
    pub(crate) fn new() -> Self {
        Self {
            nodes: 0,
            bytes: 0,
            depth: 0,
            warnings: Vec::new(),
            warned_null_key: false,
            warned_non_finite: false,
        }
    }

    /// Account for a generated copy before allocating another expanded subtree.
    pub(crate) fn charge_copy(&mut self, value: &Value) -> Result<(), String> {
        self.enter_depth()?;
        self.charge(value.as_str().map_or(0, str::len))?;
        match value {
            Value::Array(items) => {
                for item in items {
                    self.charge_copy(item)?;
                }
            }
            Value::Object(map) => {
                for (key, item) in map {
                    self.charge(key.len())?;
                    self.charge_copy(item)?;
                }
            }
            _ => {}
        }
        self.leave_depth();
        Ok(())
    }

    pub(crate) fn charge(&mut self, extra_bytes: usize) -> Result<(), String> {
        self.nodes = self.nodes.saturating_add(1);
        self.bytes = self.bytes.saturating_add(extra_bytes);
        if self.nodes > MAX_YAML_NODES {
            return Err(format!(
                "YAML document exceeded safety budget ({MAX_YAML_NODES} nodes; possible anchor/alias expansion bomb)"
            ));
        }
        if self.bytes > MAX_YAML_BYTES {
            return Err(format!(
                "YAML document exceeded safety budget ({MAX_YAML_BYTES} bytes; possible anchor/alias expansion bomb)"
            ));
        }
        Ok(())
    }

    fn enter_depth(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_YAML_DEPTH {
            return Err(format!(
                "YAML nesting depth exceeded safety limit ({MAX_YAML_DEPTH})"
            ));
        }
        Ok(())
    }

    fn leave_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn warn_null_key(&mut self) {
        if !self.warned_null_key {
            self.warned_null_key = true;
            self.warnings
                .push("YAML mapping contains a null key; coerced to `\"null\"`".into());
        }
    }

    fn warn_non_finite(&mut self, value: f64) {
        if !self.warned_non_finite {
            self.warned_non_finite = true;
            self.warnings.push(format!(
                "YAML contains non-finite floating-point value `{value}`; coerced to `null`"
            ));
        }
    }
}

struct BudgetSeed<'a>(&'a mut YamlBudget);

impl<'de> DeserializeSeed<'de> for BudgetSeed<'_> {
    type Value = serde_yaml_ng::Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(TolerantYamlVisitor(self.0))
    }
}

struct TolerantYamlVisitor<'a>(&'a mut YamlBudget);

impl<'de> Visitor<'de> for TolerantYamlVisitor<'_> {
    type Value = serde_yaml_ng::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any valid YAML value")
    }

    fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
        self.0.charge(1).map_err(E::custom)?;
        Ok(serde_yaml_ng::Value::Bool(v))
    }

    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
        self.0.charge(8).map_err(E::custom)?;
        Ok(serde_yaml_ng::Value::Number(v.into()))
    }

    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
        self.0.charge(8).map_err(E::custom)?;
        Ok(serde_yaml_ng::Value::Number(v.into()))
    }

    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
        self.0.charge(8).map_err(E::custom)?;
        Ok(serde_yaml_ng::Value::Number(v.into()))
    }

    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
        self.0.charge(v.len()).map_err(E::custom)?;
        Ok(serde_yaml_ng::Value::String(v.to_owned()))
    }

    fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
        self.0.charge(v.len()).map_err(E::custom)?;
        Ok(serde_yaml_ng::Value::String(v))
    }

    fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        self.0.charge(1).map_err(E::custom)?;
        Ok(serde_yaml_ng::Value::Null)
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        self.0.charge(1).map_err(E::custom)?;
        Ok(serde_yaml_ng::Value::Null)
    }

    fn visit_some<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        BudgetSeed(self.0).deserialize(deserializer)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        self.0.charge(1).map_err(serde::de::Error::custom)?;
        self.0.enter_depth().map_err(serde::de::Error::custom)?;
        let mut out = Vec::new();
        while let Some(elem) = seq.next_element_seed(BudgetSeed(self.0))? {
            out.push(elem);
        }
        self.0.leave_depth();
        Ok(serde_yaml_ng::Value::Sequence(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        self.0.charge(1).map_err(serde::de::Error::custom)?;
        self.0.enter_depth().map_err(serde::de::Error::custom)?;
        let mut mapping = serde_yaml_ng::Mapping::new();
        while let Some(key) = map.next_key_seed(BudgetSeed(self.0))? {
            let value = map.next_value_seed(BudgetSeed(self.0))?;
            if key == serde_yaml_ng::Value::Null {
                self.0.warn_null_key();
            }
            if key == serde_yaml_ng::Value::String("<<".into()) {
                if let Some(existing) = mapping.get_mut(&key) {
                    match existing {
                        serde_yaml_ng::Value::Sequence(seq) => seq.push(value),
                        prev => {
                            let first = std::mem::replace(prev, serde_yaml_ng::Value::Null);
                            *prev = serde_yaml_ng::Value::Sequence(vec![first, value]);
                        }
                    }
                } else {
                    mapping.insert(key, value);
                }
            } else {
                // Last-wins duplicate-key tolerance for messy subscription YAML.
                mapping.insert(key, value);
            }
        }
        self.0.leave_depth();
        Ok(serde_yaml_ng::Value::Mapping(mapping))
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        self.0.charge(1).map_err(serde::de::Error::custom)?;
        self.0.enter_depth().map_err(serde::de::Error::custom)?;
        let (_tag, variant): (String, _) = data.variant()?;
        let inner = variant.newtype_variant_seed(BudgetSeed(self.0))?;
        self.0.leave_depth();
        Ok(inner)
    }
}

fn apply_merge_budgeted(
    val: &mut serde_yaml_ng::Value,
    budget: &mut YamlBudget,
    stage: &str,
) -> Result<(), CompileDiagnostic> {
    budget.enter_depth().map_err(|msg| CompileDiagnostic {
        stage: stage.to_owned(),
        line: None,
        column: None,
        message: msg,
    })?;
    let res = match val {
        serde_yaml_ng::Value::Sequence(seq) => {
            for item in seq.iter_mut() {
                apply_merge_budgeted(item, budget, stage)?;
            }
            Ok(())
        }
        serde_yaml_ng::Value::Mapping(map) => {
            let merge_key = serde_yaml_ng::Value::String("<<".into());
            let mut merged_from: Vec<serde_yaml_ng::Mapping> = Vec::new();
            if let Some(mut merge_val) = map.remove(&merge_key) {
                apply_merge_budgeted(&mut merge_val, budget, stage)?;
                match merge_val {
                    serde_yaml_ng::Value::Mapping(m) => merged_from.push(m),
                    serde_yaml_ng::Value::Sequence(items) => {
                        for item in items {
                            match item {
                                serde_yaml_ng::Value::Mapping(m) => merged_from.push(m),
                                serde_yaml_ng::Value::Null => {}
                                _ => {
                                    return Err(CompileDiagnostic {
                                        stage: stage.to_owned(),
                                        line: None,
                                        column: None,
                                        message:
                                            "YAML merge key `<<` sequence must contain mappings"
                                                .into(),
                                    });
                                }
                            }
                        }
                    }
                    serde_yaml_ng::Value::Null => {}
                    _ => {
                        return Err(CompileDiagnostic {
                            stage: stage.to_owned(),
                            line: None,
                            column: None,
                            message: "YAML merge key `<<` value must be a mapping or sequence of mappings".into(),
                        });
                    }
                }
            }

            for (_, v) in map.iter_mut() {
                apply_merge_budgeted(v, budget, stage)?;
            }

            if !merged_from.is_empty() {
                let mut combined = serde_yaml_ng::Mapping::new();
                // Earlier entries in `<<: [a, b]` take precedence over later ones, and explicit
                // keys in the current mapping take highest precedence.
                for source in merged_from.into_iter().rev() {
                    for (k, v) in source {
                        charge_yaml_subtree(&v, budget, stage)?;
                        combined.insert(k, v);
                    }
                }
                let explicit = std::mem::take(map);
                for (k, v) in explicit {
                    combined.insert(k, v);
                }
                *map = combined;
            }
            Ok(())
        }
        serde_yaml_ng::Value::Tagged(tagged) => {
            apply_merge_budgeted(&mut tagged.value, budget, stage)
        }
        _ => Ok(()),
    };
    budget.leave_depth();
    res
}

fn charge_yaml_subtree(
    val: &serde_yaml_ng::Value,
    budget: &mut YamlBudget,
    stage: &str,
) -> Result<(), CompileDiagnostic> {
    let extra = match val {
        serde_yaml_ng::Value::String(s) => s.len(),
        _ => 8,
    };
    budget.charge(extra).map_err(|msg| CompileDiagnostic {
        stage: stage.to_owned(),
        line: None,
        column: None,
        message: msg,
    })?;
    match val {
        serde_yaml_ng::Value::Sequence(items) => {
            for item in items {
                charge_yaml_subtree(item, budget, stage)?;
            }
        }
        serde_yaml_ng::Value::Mapping(map) => {
            for (k, v) in map {
                charge_yaml_subtree(k, budget, stage)?;
                charge_yaml_subtree(v, budget, stage)?;
            }
        }
        serde_yaml_ng::Value::Tagged(tagged) => charge_yaml_subtree(&tagged.value, budget, stage)?,
        _ => {}
    }
    Ok(())
}

/// Parsed YAML root mapping together with any non-fatal coercion warnings.
pub(crate) struct ParsedYamlObject {
    pub map: Map<String, Value>,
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
    Ok(parse_yaml_object_with_warnings(raw, stage, allow_empty)?.map(|parsed| parsed.map))
}

/// Parses a YAML string into a JSON object (`serde_json::Map`) with duplicate-key last-wins
/// tolerance, anchor/alias expansion size budget enforcement, and non-fatal coercion warnings.
pub(crate) fn parse_yaml_object_with_warnings(
    raw: &str,
    stage: &str,
    allow_empty: bool,
) -> Result<Option<ParsedYamlObject>, CompileDiagnostic> {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    if allow_empty && raw.trim().is_empty() {
        return Ok(None);
    }

    let mut budget = YamlBudget::new();
    let de = serde_yaml_ng::Deserializer::from_str(raw);
    let mut yaml_val = BudgetSeed(&mut budget).deserialize(de).map_err(|err| {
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

    apply_merge_budgeted(&mut yaml_val, &mut budget, stage)?;

    let json_val = yaml_value_to_json(yaml_val, stage, &mut budget)?;
    match json_val {
        Value::Object(map) => Ok(Some(ParsedYamlObject {
            map,
            warnings: budget.warnings,
        })),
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
/// Plain keys are deep-merged (mappings recurse, everything else replaces). Top-level sequences
/// (`rules`, `proxies`, `proxy-groups`, `listeners`, `tunnels`) accept flat (`prepend-*`,
/// `append-*`, `delete-*`) or nested (`{ prepend, append, delete }`) patches, and `sub-rules`
/// accepts per-sub-rule patches. Patches run after deep merge in order `delete`, `prepend`,
/// `append`.
///
/// Returns `Ok(None)` when the overlay is empty.
pub(crate) fn apply_merge_yaml(
    doc: &mut Value,
    merge_yaml: &str,
    stage: &str,
) -> Result<Option<MergeOutcome>, CompileDiagnostic> {
    let Some(parsed) = parse_yaml_object_with_warnings(merge_yaml, stage, true)? else {
        return Ok(None);
    };
    let mut overlay_map = parsed.map;
    let parse_warnings = parsed.warnings;

    let mut patches = Vec::new();
    for target in SEQ_TARGETS {
        let patch = take_seq_patch(&mut overlay_map, target, stage)?;
        if !patch.is_empty() {
            patches.push((target, patch));
        }
    }
    let sub_rule_patches = take_sub_rule_patches(&mut overlay_map, stage)?;

    deep_merge_value(doc, Value::Object(overlay_map));

    let root_map = doc.as_object_mut().ok_or_else(|| CompileDiagnostic {
        stage: stage.to_owned(),
        line: None,
        column: None,
        message: "compiled document root must remain a mapping".into(),
    })?;

    let mut outcome = MergeOutcome {
        warnings: parse_warnings,
    };
    for (target, patch) in patches {
        apply_seq_patch(root_map, target, patch, stage, &mut outcome.warnings)?;
    }
    for (sub_name, patch) in sub_rule_patches {
        apply_sub_rule_patch(root_map, &sub_name, patch, stage, &mut outcome.warnings)?;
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

    if let Some(Value::Object(map)) = overlay.get(key) {
        if map.is_empty() {
            return Err(CompileDiagnostic {
                stage: stage.to_owned(),
                line: None,
                column: None,
                message: format!(
                    "nested directive `{key}` must not be an empty mapping; expected a sequence or one of `prepend`, `append`, `delete`"
                ),
            });
        }
        if let Some(unknown) = map.keys().find(|k| !SEQ_OPS.contains(&k.as_str())) {
            return Err(CompileDiagnostic {
                stage: stage.to_owned(),
                line: None,
                column: None,
                message: format!(
                    "unknown nested directive `{key}.{unknown}`; expected one of `prepend`, `append`, `delete`"
                ),
            });
        }
        if let Some(Value::Object(mut map)) = overlay.remove(key) {
            for op in SEQ_OPS {
                if let Some(value) = map.remove(op) {
                    let items = directive_items(&format!("{key}.{op}"), value, stage)?;
                    patch.list_mut(op).extend(items);
                }
            }
        }
    }

    Ok(patch)
}

fn take_sub_rule_patches(
    overlay: &mut Map<String, Value>,
    stage: &str,
) -> Result<Vec<(String, SeqPatch)>, CompileDiagnostic> {
    let mut collected: Map<String, Value> = Map::new();
    let mut patch_map: std::collections::BTreeMap<String, SeqPatch> =
        std::collections::BTreeMap::new();

    for op in SEQ_OPS {
        let directive = format!("{op}-sub-rules");
        if let Some(value) = overlay.remove(&directive) {
            match value {
                Value::Null => {}
                Value::Object(map) => {
                    for (sub_name, sub_val) in map {
                        let items =
                            directive_items(&format!("{directive}.{sub_name}"), sub_val, stage)?;
                        patch_map
                            .entry(sub_name)
                            .or_default()
                            .list_mut(op)
                            .extend(items);
                    }
                }
                other => {
                    return Err(CompileDiagnostic {
                        stage: stage.to_owned(),
                        line: None,
                        column: None,
                        message: format!(
                            "directive `{directive}` must be a YAML mapping of sub-rule name to sequence, found {}",
                            json_kind_name(&other)
                        ),
                    });
                }
            }
        }
    }

    if let Some(Value::Object(sub_map)) = overlay.remove("sub-rules") {
        for (sub_name, sub_val) in sub_map {
            if let Value::Object(mut nested) = sub_val {
                if nested.is_empty() {
                    return Err(CompileDiagnostic {
                        stage: stage.to_owned(),
                        line: None,
                        column: None,
                        message: format!(
                            "nested directive `sub-rules.{sub_name}` must not be empty; expected a sequence or one of `prepend`, `append`, `delete`"
                        ),
                    });
                }
                if let Some(unknown) = nested.keys().find(|k| !SEQ_OPS.contains(&k.as_str())) {
                    return Err(CompileDiagnostic {
                        stage: stage.to_owned(),
                        line: None,
                        column: None,
                        message: format!(
                            "unknown nested directive `sub-rules.{sub_name}.{unknown}`; expected one of `prepend`, `append`, `delete`"
                        ),
                    });
                }
                let entry = patch_map.entry(sub_name).or_default();
                for op in SEQ_OPS {
                    if let Some(value) = nested.remove(op) {
                        let items = directive_items(&format!("sub-rules.{op}"), value, stage)?;
                        entry.list_mut(op).extend(items);
                    }
                }
            } else {
                collected.insert(sub_name, sub_val);
            }
        }
        if !collected.is_empty() {
            overlay.insert("sub-rules".into(), Value::Object(collected));
        }
    }

    Ok(patch_map
        .into_iter()
        .filter(|(_, patch)| !patch.is_empty())
        .collect())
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

    // Names re-added in the same overlay keep their references across groups/rules/etc.
    let re_added: HashSet<String> = if target.is_outbound() {
        patch
            .prepend
            .iter()
            .chain(patch.append.iter())
            .filter_map(entry_name)
            .collect()
    } else {
        HashSet::new()
    };

    if !patch.delete.is_empty() {
        let mut existing = extract_existing_array(root_map, key, stage)?;
        if target == SeqTarget::Rules {
            delete_rules(&mut existing, &patch.delete, key, warnings);
            root_map.insert(key.to_owned(), Value::Array(existing));
        } else if target.is_named() {
            let removed = delete_named(&mut existing, &patch.delete, key, warnings);
            root_map.insert(key.to_owned(), Value::Array(existing));
            if target.is_outbound() {
                let permanently_removed: HashSet<String> =
                    removed.difference(&re_added).cloned().collect();
                remove_deleted_outbound_references(root_map, &permanently_removed);
            }
        } else {
            // Tunnels: match by trimmed string or exact JSON equality.
            delete_tunnels(&mut existing, &patch.delete, key, warnings);
            root_map.insert(key.to_owned(), Value::Array(existing));
        }
    }
    if !patch.prepend.is_empty() {
        if target.is_named() {
            prepend_named_items(root_map, key, patch.prepend, stage)?;
        } else {
            prepend_list_items(root_map, key, patch.prepend, stage)?;
        }
    }
    if !patch.append.is_empty() {
        if target == SeqTarget::Rules {
            append_rules_before_match(root_map, key, patch.append, stage)?;
        } else if target.is_named() {
            append_named_items(root_map, key, patch.append, stage)?;
        } else {
            append_list_items(root_map, key, patch.append, stage)?;
        }
    }
    Ok(())
}

fn apply_sub_rule_patch(
    root_map: &mut Map<String, Value>,
    sub_name: &str,
    patch: SeqPatch,
    stage: &str,
    warnings: &mut Vec<String>,
) -> Result<(), CompileDiagnostic> {
    let sub_map = match root_map.get_mut("sub-rules") {
        Some(Value::Object(map)) => map,
        None | Some(Value::Null) => {
            root_map.insert("sub-rules".into(), Value::Object(Map::new()));
            match root_map.get_mut("sub-rules") {
                Some(Value::Object(map)) => map,
                _ => unreachable!("inserted sub-rules object"),
            }
        }
        Some(other) => {
            return Err(CompileDiagnostic {
                stage: stage.to_owned(),
                line: None,
                column: None,
                message: format!(
                    "target field `sub-rules` must be a YAML mapping, found {}",
                    json_kind_name(other)
                ),
            });
        }
    };

    let target_label = format!("sub-rules.{sub_name}");
    let mut existing = match sub_map.remove(sub_name) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => arr,
        Some(other) => {
            return Err(CompileDiagnostic {
                stage: stage.to_owned(),
                line: None,
                column: None,
                message: format!(
                    "target field `{target_label}` must be a YAML sequence, found {}",
                    json_kind_name(&other)
                ),
            });
        }
    };

    if !patch.delete.is_empty() {
        delete_rules(&mut existing, &patch.delete, &target_label, warnings);
    }
    if !patch.prepend.is_empty() {
        let mut combined = patch.prepend;
        combined.extend(existing);
        existing = combined;
    }
    if !patch.append.is_empty() {
        insert_rules_before_match(&mut existing, patch.append);
    }
    sub_map.insert(sub_name.to_owned(), Value::Array(existing));
    Ok(())
}

/// Canonical rule text used to match `delete` entries (comma-separated segments trimmed).
fn rule_key(rule: &str) -> String {
    rule.split(',').map(str::trim).collect::<Vec<_>>().join(",")
}

/// Returns `true` when `rule` is a trailing `MATCH,...` or `FINAL,...` fallback rule.
pub(crate) fn is_match_rule(rule: &str) -> bool {
    let kind = rule.split(',').next().unwrap_or_default().trim();
    kind.eq_ignore_ascii_case("MATCH") || kind.eq_ignore_ascii_case("FINAL")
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

/// Name of a `proxies` / `proxy-groups` / `listeners` entry.
pub(crate) fn entry_name(entry: &Value) -> Option<String> {
    entry.get("name").and_then(scalar_name)
}

fn delete_rules(
    existing: &mut Vec<Value>,
    delete: &[Value],
    key: &str,
    warnings: &mut Vec<String>,
) {
    let mut wanted: Vec<(String, String)> = Vec::new();
    for item in delete {
        match item.as_str() {
            Some(rule) => {
                let canonical = rule_key(rule);
                let lower = canonical.to_ascii_lowercase();
                wanted.push((canonical, lower));
            }
            None => warnings.push(format!(
                "`delete` for `{key}` ignored a {} entry, expected a rule string",
                json_kind_name(item)
            )),
        }
    }
    let wanted_set: HashSet<&str> = wanted.iter().map(|(_, lower)| lower.as_str()).collect();
    let mut matched = HashSet::new();
    existing.retain(|rule| {
        let Some(text) = rule.as_str() else {
            return true;
        };
        let lower = rule_key(text).to_ascii_lowercase();
        if wanted_set.contains(lower.as_str()) {
            matched.insert(lower);
            false
        } else {
            true
        }
    });
    for (display, lower) in &wanted {
        if !matched.contains(lower) {
            warnings.push(format!(
                "`delete` for `{key}`: no rule `{display}` to remove"
            ));
        }
    }
}

fn delete_tunnels(
    existing: &mut Vec<Value>,
    delete: &[Value],
    key: &str,
    warnings: &mut Vec<String>,
) {
    for item in delete {
        let before_len = existing.len();
        if let Some(text) = item.as_str() {
            let needle = rule_key(text).to_ascii_lowercase();
            existing.retain(|entry| {
                entry
                    .as_str()
                    .is_none_or(|s| rule_key(s).to_ascii_lowercase() != needle)
            });
            if existing.len() == before_len {
                warnings.push(format!(
                    "`delete` for `{key}`: no tunnel `{}` to remove",
                    text.trim()
                ));
            }
        } else {
            existing.retain(|entry| entry != item);
            if existing.len() == before_len {
                warnings.push(format!("`delete` for `{key}`: no matching tunnel entry"));
            }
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

/// Removes `removed` outbound names from `proxy-groups[].proxies`, `proxies[].dialer-proxy`,
/// `sub-rules`, `listeners[].proxy`, `tunnels`, and DNS `#GroupName` tags.
fn remove_deleted_outbound_references(
    root_map: &mut Map<String, Value>,
    removed: &HashSet<String>,
) {
    if removed.is_empty() {
        return;
    }

    if let Some(Value::Array(groups)) = root_map.get_mut("proxy-groups") {
        for group in groups.iter_mut().filter_map(Value::as_object_mut) {
            if let Some(Value::Array(members)) = group.get_mut("proxies") {
                members.retain(|member| scalar_name(member).is_none_or(|n| !removed.contains(&n)));
            }
        }
    }

    if let Some(Value::Array(proxies)) = root_map.get_mut("proxies") {
        for proxy in proxies.iter_mut().filter_map(Value::as_object_mut) {
            if proxy
                .get("dialer-proxy")
                .and_then(scalar_name)
                .is_some_and(|name| removed.contains(&name))
            {
                proxy.remove("dialer-proxy");
            }
        }
    }

    if let Some(Value::Object(sub_rules)) = root_map.get_mut("sub-rules") {
        for rules_val in sub_rules.values_mut() {
            if let Value::Array(rules) = rules_val {
                let mut updated = Vec::with_capacity(rules.len());
                for rule in rules.drain(..) {
                    let Some(text) = rule.as_str() else {
                        updated.push(rule);
                        continue;
                    };
                    if let Some(policy) = sub_rule_target_policy(text)
                        && removed.contains(policy)
                    {
                        if is_match_rule(text) {
                            let kind = text.split(',').next().unwrap_or("MATCH").trim();
                            updated.push(Value::String(format!("{kind},DIRECT")));
                        }
                        continue;
                    }
                    updated.push(rule);
                }
                *rules = updated;
            }
        }
    }

    if let Some(Value::Array(listeners)) = root_map.get_mut("listeners") {
        for listener in listeners.iter_mut().filter_map(Value::as_object_mut) {
            if listener
                .get("proxy")
                .and_then(scalar_name)
                .is_some_and(|name| removed.contains(&name))
            {
                listener.remove("proxy");
            }
        }
    }

    if let Some(Value::Array(tunnels)) = root_map.get_mut("tunnels") {
        tunnels.retain_mut(|tunnel| match tunnel {
            Value::Object(obj) => {
                if obj
                    .get("proxy")
                    .and_then(scalar_name)
                    .is_some_and(|name| removed.contains(&name))
                {
                    obj.remove("proxy");
                }
                true
            }
            Value::String(text) => {
                let parts: Vec<&str> = text.split(',').map(str::trim).collect();
                !(parts.len() >= 4 && removed.contains(parts[3]))
            }
            _ => true,
        });
    }

    if let Some(Value::Object(dns_map)) = root_map.get_mut("dns") {
        for list_key in [
            "nameserver",
            "fallback",
            "default-nameserver",
            "proxy-server-nameserver",
            "direct-nameserver",
        ] {
            if let Some(Value::Array(servers)) = dns_map.get_mut(list_key) {
                for server in servers.iter_mut() {
                    if let Value::String(url) = server {
                        strip_deleted_dns_proxy_tag(url, removed);
                    }
                }
            }
        }
        if let Some(Value::Object(policy_map)) = dns_map.get_mut("nameserver-policy") {
            for val in policy_map.values_mut() {
                match val {
                    Value::String(url) => strip_deleted_dns_proxy_tag(url, removed),
                    Value::Array(items) => {
                        for item in items.iter_mut() {
                            if let Value::String(url) = item {
                                strip_deleted_dns_proxy_tag(url, removed);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn sub_rule_target_policy(rule: &str) -> Option<&str> {
    let parts: Vec<&str> = rule.split(',').map(str::trim).collect();
    if parts.len() < 2 {
        return None;
    }
    if is_match_rule(rule) {
        return Some(parts[1]);
    }
    if parts.len() >= 3 {
        let last = *parts.last()?;
        if last.eq_ignore_ascii_case("no-resolve") || last.eq_ignore_ascii_case("src") {
            return parts.get(parts.len() - 2).copied();
        }
        return Some(last);
    }
    None
}

fn strip_deleted_dns_proxy_tag(url: &mut String, removed: &HashSet<String>) {
    let Some((base, fragment)) = url.split_once('#') else {
        return;
    };
    let proxy_part = fragment.split('&').next().unwrap_or(fragment).trim();
    if !removed.contains(proxy_part) {
        return;
    }
    if let Some((_, rest)) = fragment.split_once('&')
        && !rest.is_empty()
    {
        *url = format!("{base}#{rest}");
    } else {
        *url = base.to_owned();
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

/// Prepends named entries (`proxies`, `proxy-groups`, `listeners`), deduplicating by `name`
/// so incoming entries replace existing entries with the same name.
fn prepend_named_items(
    root_map: &mut Map<String, Value>,
    target_key: &str,
    items: Vec<Value>,
    stage: &str,
) -> Result<(), CompileDiagnostic> {
    let existing = extract_existing_array(root_map, target_key, stage)?;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len() + existing.len());
    for item in items {
        if let Some(name) = entry_name(&item)
            && !seen.insert(name)
        {
            continue;
        }
        out.push(item);
    }
    for item in existing {
        if let Some(name) = entry_name(&item)
            && seen.contains(&name)
        {
            continue;
        }
        out.push(item);
    }
    root_map.insert(target_key.to_owned(), Value::Array(out));
    Ok(())
}

/// Appends named entries (`proxies`, `proxy-groups`, `listeners`), deduplicating by `name`
/// so incoming entries replace existing entries with the same name.
fn append_named_items(
    root_map: &mut Map<String, Value>,
    target_key: &str,
    items: Vec<Value>,
    stage: &str,
) -> Result<(), CompileDiagnostic> {
    let existing = extract_existing_array(root_map, target_key, stage)?;
    // Keep last occurrence if `items` itself contains duplicate names.
    let mut deduped_incoming = Vec::with_capacity(items.len());
    let mut incoming_names = HashSet::new();
    for item in items.into_iter().rev() {
        if let Some(name) = entry_name(&item)
            && !incoming_names.insert(name)
        {
            continue;
        }
        deduped_incoming.push(item);
    }
    deduped_incoming.reverse();

    let mut out = Vec::with_capacity(existing.len() + deduped_incoming.len());
    for item in existing {
        if let Some(name) = entry_name(&item)
            && incoming_names.contains(&name)
        {
            continue;
        }
        out.push(item);
    }
    out.extend(deduped_incoming);
    root_map.insert(target_key.to_owned(), Value::Array(out));
    Ok(())
}

/// Appends rules BEFORE any trailing `MATCH` / `FINAL` rule so appended rules stay reachable.
fn append_rules_before_match(
    root_map: &mut Map<String, Value>,
    target_key: &str,
    items: Vec<Value>,
    stage: &str,
) -> Result<(), CompileDiagnostic> {
    let mut existing = extract_existing_array(root_map, target_key, stage)?;
    insert_rules_before_match(&mut existing, items);
    root_map.insert(target_key.to_owned(), Value::Array(existing));
    Ok(())
}

fn insert_rules_before_match(existing: &mut Vec<Value>, items: Vec<Value>) {
    if let Some(match_idx) = existing
        .iter()
        .position(|rule| rule.as_str().is_some_and(is_match_rule))
    {
        let tail = existing.split_off(match_idx);
        existing.extend(items);
        existing.extend(tail);
    } else {
        existing.extend(items);
    }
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

fn yaml_value_to_json(
    val: serde_yaml_ng::Value,
    stage: &str,
    budget: &mut YamlBudget,
) -> Result<Value, CompileDiagnostic> {
    match val {
        serde_yaml_ng::Value::Null => Ok(Value::Null),
        serde_yaml_ng::Value::Bool(b) => Ok(Value::Bool(b)),
        serde_yaml_ng::Value::Number(num) => {
            if let Some(u) = num.as_u64() {
                Ok(Value::Number(u.into()))
            } else if let Some(i) = num.as_i64() {
                Ok(Value::Number(i.into()))
            } else if let Some(f) = num.as_f64() {
                if let Some(json_num) = serde_json::Number::from_f64(f) {
                    Ok(Value::Number(json_num))
                } else {
                    budget.warn_non_finite(f);
                    Ok(Value::Null)
                }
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
                out.push(yaml_value_to_json(item, stage, budget)?);
            }
            Ok(Value::Array(out))
        }
        serde_yaml_ng::Value::Mapping(mapping) => {
            let mut out = Map::with_capacity(mapping.len());
            for (raw_key, raw_val) in mapping {
                let key = yaml_key_to_string(raw_key, stage)?;
                let val = yaml_value_to_json(raw_val, stage, budget)?;
                out.insert(key, val);
            }
            Ok(Value::Object(out))
        }
        serde_yaml_ng::Value::Tagged(tagged) => yaml_value_to_json(tagged.value, stage, budget),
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
