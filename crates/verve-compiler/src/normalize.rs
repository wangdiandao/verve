//! Final normalization: repairs references, cycles, duplicates, and malformed entries that
//! overrides (or the subscription itself) left behind so Mihomo's preflight check does not
//! reject the whole configuration.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use crate::merge::{BUILTIN_OUTBOUNDS, entry_name, json_kind_name, scalar_name};
use crate::stages::is_loopback_bind;
use crate::{CompileContext, CompileDiagnostic, CompilerStage, StageLog};

/// How many names a warning lists before summarizing the rest as "and N more".
const SHOWN_NAMES: usize = 5;

/// Rule types whose policy is the third comma-separated segment and whose payload never
/// contains commas. `PROCESS-PATH` and `PROCESS-NAME` are handled separately from the right
/// so Windows paths containing commas remain intact. Other types (logical `AND`/`OR`/`NOT`,
/// `SUB-RULE`, `*-REGEX`, unknown future types) are left untouched.
const SIMPLE_RULE_TYPES: [&str; 24] = [
    "DOMAIN",
    "DOMAIN-SUFFIX",
    "DOMAIN-KEYWORD",
    "DOMAIN-WILDCARD",
    "GEOSITE",
    "GEOIP",
    "IP-CIDR",
    "IP-CIDR6",
    "IP-SUFFIX",
    "IP-ASN",
    "SRC-GEOIP",
    "SRC-IP-ASN",
    "SRC-IP-CIDR",
    "SRC-IP-SUFFIX",
    "DST-PORT",
    "SRC-PORT",
    "IN-PORT",
    "IN-TYPE",
    "IN-USER",
    "IN-NAME",
    "UID",
    "NETWORK",
    "DSCP",
    "RULE-SET",
];

/// Stage 7: repairs the final document after runtime injection.
///
/// - removes malformed non-object `proxies` / `proxy-groups` and deduplicates names or names
///   colliding with built-in outbounds (`DIRECT`, `REJECT`, etc.);
/// - normalizes legacy scalar string `alpn` fields on `type: hysteria` proxies into single-element
///   arrays (`[alpn]`) for Mihomo compatibility;
/// - removes `proxy-groups[].proxies` members naming proxies or groups that do not exist,
///   breaks multi-hop proxy-group cycles, and removes `use` entries naming missing
///   `proxy-providers`;
/// - validates `include-all*` against non-empty sources, removes empty `proxies: []` when
///   `use`/`include-all*` provides members, and gives otherwise empty groups a `DIRECT` member;
/// - validates `proxies[].dialer-proxy` and `sub-rules` references and warns on provider
///   path-traversal (`..`);
/// - removes malformed non-string rules, drops rules targeting missing outbounds or
///   `RULE-SET` providers (preserving `PROCESS-PATH` with commas), and rewrites
///   `MATCH,<missing>` to `MATCH,DIRECT`;
/// - replaces any loopback `bind-address` with `*` when `allow-lan` is on.
///
/// Every repair is reported as a [`crate::StageLogLevel::Warning`] log.
#[derive(Debug, Default)]
pub struct NormalizeStage;

impl CompilerStage for NormalizeStage {
    fn name(&self) -> &'static str {
        "normalize"
    }

    fn apply(
        &self,
        _ctx: &CompileContext,
        doc: &mut Value,
    ) -> Result<Vec<StageLog>, CompileDiagnostic> {
        let root_map = doc.as_object_mut().ok_or_else(|| CompileDiagnostic {
            stage: self.name().into(),
            line: None,
            column: None,
            message: "compiled document root must remain a mapping".into(),
        })?;

        let mut warnings = Vec::new();
        crate::chains::expand(root_map).map_err(|message| CompileDiagnostic {
            stage: self.name().into(),
            line: None,
            column: None,
            message,
        })?;
        fix_bind_address(root_map, &mut warnings);
        clean_proxies_and_groups_definitions(root_map, &mut warnings);
        normalize_hysteria_alpn(root_map, &mut warnings);
        clean_groups(root_map, &mut warnings);
        if let Some(cycle) = clean_dialer_proxies(root_map, &mut warnings) {
            return Err(CompileDiagnostic {
                stage: self.name().into(),
                line: None,
                column: None,
                message: format!("dialer-proxy cycle: {cycle}"),
            });
        }
        clean_rules(root_map, &mut warnings);
        clean_sub_rules(root_map, &mut warnings);
        warn_provider_path_traversal(root_map, &mut warnings);

        Ok(warnings
            .into_iter()
            .map(|message| StageLog::warning(self.name(), message))
            .collect())
    }
}

fn fix_bind_address(root_map: &mut Map<String, Value>, warnings: &mut Vec<String>) {
    let allow_lan = root_map.get("allow-lan").and_then(Value::as_bool) == Some(true);
    let Some(addr) = root_map.get("bind-address").and_then(Value::as_str) else {
        return;
    };
    if allow_lan && is_loopback_bind(addr) {
        warnings.push(format!(
            "`bind-address` `{addr}` is a loopback address while `allow-lan` is on; changed to `*`"
        ));
        root_map.insert("bind-address".into(), Value::String("*".into()));
    }
}

fn is_builtin(name: &str) -> bool {
    BUILTIN_OUTBOUNDS
        .iter()
        .any(|builtin| builtin.eq_ignore_ascii_case(name))
}

fn names_in(root_map: &Map<String, Value>, key: &str) -> HashSet<String> {
    root_map
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(entry_name)
        .collect()
}

/// Names that `proxy-groups[].proxies` and rule policies may reference.
fn known_outbounds(root_map: &Map<String, Value>) -> HashSet<String> {
    let mut known = names_in(root_map, "proxies");
    known.extend(names_in(root_map, "proxy-groups"));
    known
}

fn summarize(names: &[String]) -> String {
    let mut out = names
        .iter()
        .take(SHOWN_NAMES)
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > SHOWN_NAMES {
        out.push_str(&format!(" and {} more", names.len() - SHOWN_NAMES));
    }
    out
}

/// Removes non-object entries, entries colliding with built-in outbounds, and duplicate names
/// across `proxies` and `proxy-groups`.
fn clean_proxies_and_groups_definitions(
    root_map: &mut Map<String, Value>,
    warnings: &mut Vec<String>,
) {
    let mut seen_names: HashSet<String> = HashSet::new();

    if let Some(Value::Array(proxies)) = root_map.get_mut("proxies") {
        let mut malformed = 0usize;
        let mut builtin_collisions = Vec::new();
        let mut duplicates = Vec::new();
        proxies.retain(|entry| {
            if !entry.is_object() {
                malformed += 1;
                return false;
            }
            let Some(name) = entry_name(entry) else {
                malformed += 1;
                return false;
            };
            if name.trim().is_empty() {
                malformed += 1;
                return false;
            }
            if is_builtin(&name) {
                builtin_collisions.push(name);
                return false;
            }
            if !seen_names.insert(name.clone()) {
                duplicates.push(name);
                return false;
            }
            true
        });
        if malformed > 0 {
            warnings.push(format!(
                "removed {malformed} malformed non-object or unnamed entry/entries from `proxies`"
            ));
        }
        if !builtin_collisions.is_empty() {
            warnings.push(format!(
                "removed proxy/proxies colliding with built-in outbound name(s): {}",
                summarize(&builtin_collisions)
            ));
        }
        if !duplicates.is_empty() {
            warnings.push(format!(
                "removed duplicate proxy name(s): {}",
                summarize(&duplicates)
            ));
        }
    }

    if let Some(Value::Array(groups)) = root_map.get_mut("proxy-groups") {
        let mut malformed = 0usize;
        let mut builtin_collisions = Vec::new();
        let mut duplicates = Vec::new();
        groups.retain(|entry| {
            if !entry.is_object() {
                malformed += 1;
                return false;
            }
            let Some(name) = entry_name(entry) else {
                malformed += 1;
                return false;
            };
            if name.trim().is_empty() {
                malformed += 1;
                return false;
            }
            if is_builtin(&name) {
                builtin_collisions.push(name);
                return false;
            }
            if !seen_names.insert(name.clone()) {
                duplicates.push(name);
                return false;
            }
            true
        });
        if malformed > 0 {
            warnings.push(format!(
                "removed {malformed} malformed non-object or unnamed entry/entries from `proxy-groups`"
            ));
        }
        if !builtin_collisions.is_empty() {
            warnings.push(format!(
                "removed proxy-group(s) colliding with built-in outbound name(s): {}",
                summarize(&builtin_collisions)
            ));
        }
        if !duplicates.is_empty() {
            warnings.push(format!(
                "removed duplicate proxy-group name(s): {}",
                summarize(&duplicates)
            ));
        }
    }
}

/// Normalizes legacy scalar string `alpn` values on `type: hysteria` proxies into single-element
/// arrays (`["h3"]`) so Mihomo preflight does not reject older Hysteria subscriptions.
fn normalize_hysteria_alpn(root_map: &mut Map<String, Value>, warnings: &mut Vec<String>) {
    let Some(Value::Array(proxies)) = root_map.get_mut("proxies") else {
        return;
    };
    let mut normalized = Vec::new();
    for proxy in proxies.iter_mut() {
        let Some(obj) = proxy.as_object_mut() else {
            continue;
        };
        let is_hysteria = obj
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("hysteria"));
        if !is_hysteria {
            continue;
        }
        let Some(alpn_str) = obj.get("alpn").and_then(Value::as_str) else {
            continue;
        };
        let trimmed = alpn_str.trim();
        let replacement = if trimmed.is_empty() {
            Value::Array(Vec::new())
        } else {
            Value::Array(vec![Value::String(trimmed.to_owned())])
        };
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("unnamed")
            .to_owned();
        obj.insert("alpn".into(), replacement);
        normalized.push(name);
    }
    if !normalized.is_empty() {
        warnings.push(format!(
            "normalized scalar `alpn` to a list on hysteria proxy/proxies: {}",
            summarize(&normalized)
        ));
    }
}

fn clean_groups(root_map: &mut Map<String, Value>, warnings: &mut Vec<String>) {
    let known = known_outbounds(root_map);
    let has_any_proxies = root_map
        .get("proxies")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty());
    let providers: HashSet<String> = root_map
        .get("proxy-providers")
        .and_then(Value::as_object)
        .map(|providers| providers.keys().cloned().collect())
        .unwrap_or_default();
    let has_any_providers = !providers.is_empty();

    let Some(Value::Array(groups)) = root_map.get_mut("proxy-groups") else {
        return;
    };

    // Pass 1: remove unknown / self-referencing members and unknown proxy-providers.
    for group in groups.iter_mut().filter_map(Value::as_object_mut) {
        let name = group.get("name").and_then(scalar_name).unwrap_or_default();
        let mut removed = Vec::new();

        if let Some(Value::Array(members)) = group.get_mut("proxies") {
            members.retain(|member| match scalar_name(member) {
                Some(target)
                    if target != name && (is_builtin(&target) || known.contains(&target)) =>
                {
                    true
                }
                Some(target) => {
                    removed.push(target);
                    false
                }
                None => {
                    removed.push(format!("<{}>", json_kind_name(member)));
                    false
                }
            });
        }
        if let Some(Value::Array(uses)) = group.get_mut("use") {
            uses.retain(|provider| match scalar_name(provider) {
                Some(provider_name) if providers.contains(&provider_name) => true,
                Some(provider_name) => {
                    removed.push(provider_name);
                    false
                }
                None => {
                    removed.push(format!("<{}>", json_kind_name(provider)));
                    false
                }
            });
        }
        if !removed.is_empty() {
            warnings.push(format!(
                "proxy group `{name}`: removed unknown members {}",
                summarize(&removed)
            ));
        }
    }

    // Pass 2: detect and break multi-hop cycles (e.g. A -> B -> A) via 3-color DFS.
    break_proxy_group_cycles(groups, warnings);

    // Pass 3: finalize empty `use` / `proxies` and fallback to `DIRECT` when no source remains.
    for group in groups.iter_mut().filter_map(Value::as_object_mut) {
        let name = group.get("name").and_then(scalar_name).unwrap_or_default();
        if group
            .get("use")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
        {
            group.remove("use");
        }
        let non_empty_proxies = group
            .get("proxies")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty());
        let non_empty_use = group
            .get("use")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty());

        let include_all = group.get("include-all").and_then(Value::as_bool) == Some(true);
        let include_all_proxies =
            group.get("include-all-proxies").and_then(Value::as_bool) == Some(true);
        let include_all_providers =
            group.get("include-all-providers").and_then(Value::as_bool) == Some(true);

        let effective_include_all = (include_all && (has_any_proxies || has_any_providers))
            || (include_all_proxies && has_any_proxies)
            || (include_all_providers && has_any_providers);

        if !non_empty_proxies && (non_empty_use || effective_include_all) {
            // Remove empty `proxies: []` when `use` / `include-all*` supplies members.
            if group
                .get("proxies")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            {
                group.remove("proxies");
            }
        } else if !non_empty_proxies && !non_empty_use && !effective_include_all {
            group.insert(
                "proxies".into(),
                Value::Array(vec![Value::String("DIRECT".into())]),
            );
            warnings.push(format!(
                "proxy group `{name}` has no members; added `DIRECT`"
            ));
        }
    }
}

fn break_proxy_group_cycles(groups: &mut [Value], warnings: &mut Vec<String>) {
    let mut name_to_idx: HashMap<String, usize> = HashMap::new();
    let mut names: Vec<String> = Vec::with_capacity(groups.len());
    for (idx, group) in groups.iter().enumerate() {
        let name = entry_name(group).unwrap_or_default();
        if !name.is_empty() {
            name_to_idx.insert(name.clone(), idx);
        }
        names.push(name);
    }

    // Build adjacency list of group -> referenced group indices.
    let mut adj: Vec<Vec<(usize, String)>> = vec![Vec::new(); groups.len()];
    for (idx, group) in groups.iter().enumerate() {
        if let Some(members) = group.get("proxies").and_then(Value::as_array) {
            for member in members {
                if let Some(target) = scalar_name(member)
                    && let Some(&target_idx) = name_to_idx.get(&target)
                {
                    adj[idx].push((target_idx, target));
                }
            }
        }
    }

    // 0 = unvisited (white), 1 = visiting (gray), 2 = done (black)
    let mut color = vec![0u8; groups.len()];
    let mut edges_to_remove: Vec<(usize, String)> = Vec::new();

    fn dfs(
        u: usize,
        adj: &[Vec<(usize, String)>],
        color: &mut [u8],
        edges_to_remove: &mut Vec<(usize, String)>,
    ) {
        color[u] = 1;
        for (v, target_name) in &adj[u] {
            match color[*v] {
                0 => dfs(*v, adj, color, edges_to_remove),
                1 => edges_to_remove.push((u, target_name.clone())),
                _ => {}
            }
        }
        color[u] = 2;
    }

    for i in 0..groups.len() {
        if color[i] == 0 {
            dfs(i, &adj, &mut color, &mut edges_to_remove);
        }
    }

    for (group_idx, target_name) in edges_to_remove {
        if let Some(group_obj) = groups[group_idx].as_object_mut()
            && let Some(Value::Array(members)) = group_obj.get_mut("proxies")
        {
            let before = members.len();
            members.retain(|m| scalar_name(m).as_deref() != Some(target_name.as_str()));
            if members.len() < before {
                warnings.push(format!(
                    "proxy group `{}`: broke cyclic reference to `{}`",
                    names[group_idx], target_name
                ));
            }
        }
    }
}

fn clean_dialer_proxies(
    root_map: &mut Map<String, Value>,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let known = known_outbounds(root_map);
    let proxies = root_map.get_mut("proxies")?.as_array_mut()?;
    let mut edges = Vec::new();
    for proxy in proxies.iter_mut().filter_map(Value::as_object_mut) {
        let Some(dialer) = proxy.get("dialer-proxy").and_then(scalar_name) else {
            continue;
        };
        if dialer.trim().is_empty() || is_builtin(&dialer) {
            continue;
        }
        let proxy_name = proxy
            .get("name")
            .and_then(scalar_name)
            .unwrap_or_else(|| "<unnamed>".into());
        if known.contains(&dialer) {
            edges.push((proxy_name, dialer));
            continue;
        }
        proxy.remove("dialer-proxy");
        warnings.push(format!(
            "proxy `{proxy_name}`: removed dangling `dialer-proxy` `{dialer}`"
        ));
    }
    let cycle = crate::dialer::find_cycle(&edges)?;
    let mut path = cycle.iter().take(SHOWN_NAMES).copied().collect::<Vec<_>>();
    if cycle.len() > SHOWN_NAMES {
        path.push("…");
    }
    path.push(cycle[0]);
    Some(path.join(" -> "))
}

enum ParsedRule<'a> {
    Match { kind: &'a str, policy: &'a str },
    RuleSet { provider: &'a str, policy: &'a str },
    Policy(&'a str),
    Opaque,
}

/// Inspects a rule string for policy and `RULE-SET` provider references.
fn inspect_rule(rule: &str) -> ParsedRule<'_> {
    let mut parts = rule.split(',').map(str::trim);
    let Some(kind) = parts.next() else {
        return ParsedRule::Opaque;
    };
    if kind.eq_ignore_ascii_case("MATCH") || kind.eq_ignore_ascii_case("FINAL") {
        return match parts.next() {
            Some(policy) => ParsedRule::Match { kind, policy },
            None => ParsedRule::Opaque,
        };
    }
    if kind.eq_ignore_ascii_case("PROCESS-PATH") || kind.eq_ignore_ascii_case("PROCESS-NAME") {
        // Parse from the right so Windows paths containing commas (e.g.
        // `PROCESS-PATH,C:\Users\Doe, John\app.exe,Proxy[,no-resolve]`) keep their policy intact.
        let all: Vec<&str> = rule.split(',').map(str::trim).collect();
        if all.len() < 3 {
            return ParsedRule::Opaque;
        }
        let last = *all.last().unwrap_or(&"");
        let policy = if (last.eq_ignore_ascii_case("no-resolve")
            || last.eq_ignore_ascii_case("src"))
            && all.len() >= 4
        {
            all[all.len() - 2]
        } else {
            last
        };
        return ParsedRule::Policy(policy);
    }
    if kind.eq_ignore_ascii_case("RULE-SET") {
        let Some(provider) = parts.next() else {
            return ParsedRule::Opaque;
        };
        let Some(policy) = parts.next() else {
            return ParsedRule::Opaque;
        };
        return ParsedRule::RuleSet { provider, policy };
    }
    if !SIMPLE_RULE_TYPES
        .iter()
        .any(|simple| simple.eq_ignore_ascii_case(kind))
    {
        return ParsedRule::Opaque;
    }
    match parts.nth(1) {
        Some(policy) => ParsedRule::Policy(policy),
        None => ParsedRule::Opaque,
    }
}

fn clean_rule_list(
    rules: &mut Vec<Value>,
    known: &HashSet<String>,
    rule_providers: &HashSet<String>,
    label: &str,
    warnings: &mut Vec<String>,
) {
    let mut malformed = 0usize;
    let mut dropped_policy = Vec::new();
    let mut dropped_provider = Vec::new();
    let mut updated = Vec::with_capacity(rules.len());

    for rule in rules.drain(..) {
        let Some(text) = rule.as_str() else {
            malformed += 1;
            continue;
        };
        if text.trim().is_empty() {
            malformed += 1;
            continue;
        }
        match inspect_rule(text) {
            ParsedRule::Match { kind, policy } => {
                if policy.is_empty() || is_builtin(policy) || known.contains(policy) {
                    updated.push(rule);
                } else {
                    let rewritten = format!("{kind},DIRECT");
                    warnings.push(format!(
                        "{label}: rewrote fallback rule `{text}` to `{rewritten}` because `{policy}` does not exist"
                    ));
                    updated.push(Value::String(rewritten));
                }
            }
            ParsedRule::RuleSet { provider, policy } => {
                if !provider.is_empty() && !rule_providers.contains(provider) {
                    dropped_provider.push(text.to_owned());
                    continue;
                }
                if policy.is_empty() || is_builtin(policy) || known.contains(policy) {
                    updated.push(rule);
                } else {
                    dropped_policy.push(text.to_owned());
                }
            }
            ParsedRule::Policy(policy) => {
                if policy.is_empty() || is_builtin(policy) || known.contains(policy) {
                    updated.push(rule);
                } else {
                    dropped_policy.push(text.to_owned());
                }
            }
            ParsedRule::Opaque => {
                updated.push(rule);
            }
        }
    }

    *rules = updated;

    if malformed > 0 {
        warnings.push(format!(
            "removed {malformed} malformed non-string or empty entry/entries from `{label}`"
        ));
    }
    if !dropped_provider.is_empty() {
        warnings.push(format!(
            "removed {} `RULE-SET` rule(s) referencing missing `rule-providers`: {}",
            dropped_provider.len(),
            summarize(&dropped_provider)
        ));
    }
    if !dropped_policy.is_empty() {
        let prefix = if label == "rules" {
            String::new()
        } else {
            format!("{label}: ")
        };
        warnings.push(format!(
            "{prefix}removed {} rule(s) targeting unknown proxies or groups: {}",
            dropped_policy.len(),
            summarize(&dropped_policy)
        ));
    }
}

fn clean_rules(root_map: &mut Map<String, Value>, warnings: &mut Vec<String>) {
    let known = known_outbounds(root_map);
    let rule_providers: HashSet<String> = root_map
        .get("rule-providers")
        .and_then(Value::as_object)
        .map(|providers| providers.keys().cloned().collect())
        .unwrap_or_default();
    let Some(Value::Array(rules)) = root_map.get_mut("rules") else {
        return;
    };
    clean_rule_list(rules, &known, &rule_providers, "rules", warnings);
}

fn clean_sub_rules(root_map: &mut Map<String, Value>, warnings: &mut Vec<String>) {
    let known = known_outbounds(root_map);
    let rule_providers: HashSet<String> = root_map
        .get("rule-providers")
        .and_then(Value::as_object)
        .map(|providers| providers.keys().cloned().collect())
        .unwrap_or_default();
    let Some(Value::Object(sub_rules)) = root_map.get_mut("sub-rules") else {
        return;
    };
    for (sub_name, sub_val) in sub_rules.iter_mut() {
        if let Value::Array(rules) = sub_val {
            let label = format!("sub-rules.{sub_name}");
            clean_rule_list(rules, &known, &rule_providers, &label, warnings);
        }
    }
}

fn warn_provider_path_traversal(root_map: &Map<String, Value>, warnings: &mut Vec<String>) {
    for section in ["proxy-providers", "rule-providers"] {
        let Some(Value::Object(providers)) = root_map.get(section) else {
            continue;
        };
        for (name, provider_val) in providers {
            let Some(path) = provider_val.get("path").and_then(Value::as_str) else {
                continue;
            };
            if path.split(['/', '\\']).any(|seg| seg.trim() == "..") {
                warnings.push(format!(
                    "{section} `{name}` declares a path-traversal `path` (`{path}`)"
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn run(doc: Value) -> (Value, Vec<String>) {
        let mut doc = doc;
        let mut warnings = Vec::new();
        let map = doc.as_object_mut().unwrap();
        fix_bind_address(map, &mut warnings);
        clean_proxies_and_groups_definitions(map, &mut warnings);
        clean_groups(map, &mut warnings);
        assert_eq!(clean_dialer_proxies(map, &mut warnings), None);
        clean_rules(map, &mut warnings);
        clean_sub_rules(map, &mut warnings);
        warn_provider_path_traversal(map, &mut warnings);
        (doc, warnings)
    }

    #[test]
    fn group_cleanup_respects_use_and_include_all() {
        let (doc, warnings) = run(json!({
            "proxies": [{"name": "a"}, {"name": 1}],
            "proxy-providers": {"p1": {}},
            "proxy-groups": [
                {"name": "g1", "type": "select", "proxies": ["a", 1, "gone", "g2", "REJECT", "g1", ["x"]], "use": ["p1", "p2"]},
                {"name": "g2", "type": "select", "proxies": ["gone"]},
                {"name": "g3", "type": "select", "include-all": true, "proxies": ["gone"]},
                {"name": "g4", "type": "select", "use": ["p1"]},
                {"name": "g5", "type": "select", "use": ["p9"]}
            ]
        }));
        assert_eq!(
            doc["proxy-groups"],
            json!([
                {"name": "g1", "type": "select", "proxies": ["a", 1, "g2", "REJECT"], "use": ["p1"]},
                {"name": "g2", "type": "select", "proxies": ["DIRECT"]},
                {"name": "g3", "type": "select", "include-all": true},
                {"name": "g4", "type": "select", "use": ["p1"]},
                {"name": "g5", "type": "select", "proxies": ["DIRECT"]}
            ])
        );
        assert_eq!(
            warnings,
            [
                "proxy group `g1`: removed unknown members `gone`, `g1`, `<sequence>`, `p2`",
                "proxy group `g2`: removed unknown members `gone`",
                "proxy group `g3`: removed unknown members `gone`",
                "proxy group `g5`: removed unknown members `p9`",
                "proxy group `g2` has no members; added `DIRECT`",
                "proxy group `g5` has no members; added `DIRECT`",
            ]
        );
    }

    #[test]
    fn rules_with_unknown_policies_are_dropped_and_match_is_rewritten_to_direct() {
        let (doc, warnings) = run(json!({
            "proxies": [{"name": "a"}],
            "proxy-groups": [{"name": "G", "type": "select", "proxies": ["a"]}],
            "rules": [
                "DOMAIN,a.com,a",
                "DOMAIN-SUFFIX,b.com,Gone",
                "IP-CIDR,1.1.1.0/24,G,no-resolve",
                "GEOIP,CN,direct",
                "PROCESS-PATH,C:\\Users\\Doe, John\\app.exe,G",
                "DOMAIN-REGEX,^x{1,3}$,Missing",
                "AND,((DOMAIN,c.com),(NETWORK,UDP)),Missing",
                "MATCH,Gone"
            ]
        }));
        assert_eq!(
            doc["rules"],
            json!([
                "DOMAIN,a.com,a",
                "IP-CIDR,1.1.1.0/24,G,no-resolve",
                "GEOIP,CN,direct",
                "PROCESS-PATH,C:\\Users\\Doe, John\\app.exe,G",
                "DOMAIN-REGEX,^x{1,3}$,Missing",
                "AND,((DOMAIN,c.com),(NETWORK,UDP)),Missing",
                "MATCH,DIRECT"
            ])
        );
        assert_eq!(
            warnings,
            [
                "rules: rewrote fallback rule `MATCH,Gone` to `MATCH,DIRECT` because `Gone` does not exist",
                "removed 1 rule(s) targeting unknown proxies or groups: `DOMAIN-SUFFIX,b.com,Gone`"
            ]
        );
    }

    #[test]
    fn loopback_bind_address_is_opened_only_with_allow_lan() {
        let (doc, warnings) = run(json!({"allow-lan": true, "bind-address": "127.0.0.1"}));
        assert_eq!(doc["bind-address"], json!("*"));
        assert_eq!(warnings.len(), 1);

        let (doc, warnings) = run(json!({"allow-lan": true, "bind-address": "127.0.0.2"}));
        assert_eq!(doc["bind-address"], json!("*"));
        assert_eq!(warnings.len(), 1);

        let (doc, warnings) = run(json!({"allow-lan": false, "bind-address": "127.0.0.1"}));
        assert_eq!(doc["bind-address"], json!("127.0.0.1"));
        assert!(warnings.is_empty());
    }
}
