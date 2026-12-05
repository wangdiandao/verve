//! Final normalization: repairs references that overrides (or the subscription itself) left
//! dangling so Mihomo's preflight check does not reject the whole configuration.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::merge::{BUILTIN_OUTBOUNDS, entry_name, json_kind_name, scalar_name};
use crate::{CompileContext, CompileDiagnostic, CompilerStage, StageLog};

/// How many names a warning lists before summarizing the rest as "and N more".
const SHOWN_NAMES: usize = 5;

/// Rule types whose policy is the third comma-separated segment and whose payload never
/// contains commas. Other types (logical `AND`/`OR`/`NOT`, `SUB-RULE`, `*-REGEX`, unknown
/// future types) are left untouched.
const SIMPLE_RULE_TYPES: [&str; 26] = [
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
    "PROCESS-PATH",
    "PROCESS-NAME",
    "UID",
    "NETWORK",
    "DSCP",
    "RULE-SET",
];

/// Stage 7: repairs the final document after runtime injection.
///
/// - removes `proxy-groups[].proxies` members naming proxies or groups that do not exist and
///   `use` entries naming missing `proxy-providers`;
/// - gives groups left without any member (no `proxies`, no `use`, no `include-all*`) a
///   single `DIRECT` member;
/// - drops rules whose policy names a proxy or group that does not exist;
/// - replaces a loopback `bind-address` with `*` when `allow-lan` is on.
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
        fix_bind_address(root_map, &mut warnings);
        clean_groups(root_map, &mut warnings);
        clean_rules(root_map, &mut warnings);

        Ok(warnings
            .into_iter()
            .map(|message| StageLog::warning(self.name(), message))
            .collect())
    }
}

fn is_loopback(addr: &str) -> bool {
    let trimmed = addr.trim();
    trimmed.eq_ignore_ascii_case("localhost")
        || trimmed == "127.0.0.1"
        || trimmed == "::1"
        || trimmed == "[::1]"
}

fn fix_bind_address(root_map: &mut Map<String, Value>, warnings: &mut Vec<String>) {
    let allow_lan = root_map.get("allow-lan").and_then(Value::as_bool) == Some(true);
    let Some(addr) = root_map.get("bind-address").and_then(Value::as_str) else {
        return;
    };
    if allow_lan && is_loopback(addr) {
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

fn clean_groups(root_map: &mut Map<String, Value>, warnings: &mut Vec<String>) {
    let known = known_outbounds(root_map);
    let providers: HashSet<String> = root_map
        .get("proxy-providers")
        .and_then(Value::as_object)
        .map(|providers| providers.keys().cloned().collect())
        .unwrap_or_default();

    let Some(Value::Array(groups)) = root_map.get_mut("proxy-groups") else {
        return;
    };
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

        if group
            .get("use")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
        {
            group.remove("use");
        }
        let non_empty = |key: &str| {
            group
                .get(key)
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty())
        };
        let include_all = [
            "include-all",
            "include-all-proxies",
            "include-all-providers",
        ]
        .iter()
        .any(|key| group.get(*key).and_then(Value::as_bool) == Some(true));
        if !non_empty("proxies") && !non_empty("use") && !include_all {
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

/// Policy referenced by a simple rule, or `None` when the rule shape is not understood.
fn rule_policy(rule: &str) -> Option<&str> {
    let mut parts = rule.split(',').map(str::trim);
    let kind = parts.next()?;
    if kind.eq_ignore_ascii_case("MATCH") || kind.eq_ignore_ascii_case("FINAL") {
        return parts.next();
    }
    if !SIMPLE_RULE_TYPES
        .iter()
        .any(|simple| simple.eq_ignore_ascii_case(kind))
    {
        return None;
    }
    parts.nth(1)
}

fn clean_rules(root_map: &mut Map<String, Value>, warnings: &mut Vec<String>) {
    let known = known_outbounds(root_map);
    let Some(Value::Array(rules)) = root_map.get_mut("rules") else {
        return;
    };
    let mut dropped = Vec::new();
    rules.retain(|rule| {
        let Some(policy) = rule.as_str().and_then(rule_policy) else {
            return true;
        };
        if policy.is_empty() || is_builtin(policy) || known.contains(policy) {
            return true;
        }
        dropped.push(rule.as_str().unwrap_or_default().to_owned());
        false
    });
    if !dropped.is_empty() {
        warnings.push(format!(
            "removed {} rule(s) targeting unknown proxies or groups: {}",
            dropped.len(),
            summarize(&dropped)
        ));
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
        clean_groups(map, &mut warnings);
        clean_rules(map, &mut warnings);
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
                {"name": "g3", "type": "select", "include-all": true, "proxies": []},
                {"name": "g4", "type": "select", "use": ["p1"]},
                {"name": "g5", "type": "select", "proxies": ["DIRECT"]}
            ])
        );
        assert_eq!(
            warnings,
            [
                "proxy group `g1`: removed unknown members `gone`, `g1`, `<sequence>`, `p2`",
                "proxy group `g2`: removed unknown members `gone`",
                "proxy group `g2` has no members; added `DIRECT`",
                "proxy group `g3`: removed unknown members `gone`",
                "proxy group `g5`: removed unknown members `p9`",
                "proxy group `g5` has no members; added `DIRECT`",
            ]
        );
    }

    #[test]
    fn rules_with_unknown_policies_are_dropped_conservatively() {
        let (doc, warnings) = run(json!({
            "proxies": [{"name": "a"}],
            "proxy-groups": [{"name": "G", "type": "select", "proxies": ["a"]}],
            "rules": [
                "DOMAIN,a.com,a",
                "DOMAIN-SUFFIX,b.com,Gone",
                "IP-CIDR,1.1.1.0/24,G,no-resolve",
                "GEOIP,CN,direct",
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
                "DOMAIN-REGEX,^x{1,3}$,Missing",
                "AND,((DOMAIN,c.com),(NETWORK,UDP)),Missing"
            ])
        );
        assert_eq!(
            warnings,
            [
                "removed 2 rule(s) targeting unknown proxies or groups: `DOMAIN-SUFFIX,b.com,Gone`, `MATCH,Gone`"
            ]
        );
    }

    #[test]
    fn loopback_bind_address_is_opened_only_with_allow_lan() {
        let (doc, warnings) = run(json!({"allow-lan": true, "bind-address": "127.0.0.1"}));
        assert_eq!(doc["bind-address"], json!("*"));
        assert_eq!(warnings.len(), 1);

        let (doc, warnings) = run(json!({"allow-lan": false, "bind-address": "127.0.0.1"}));
        assert_eq!(doc["bind-address"], json!("127.0.0.1"));
        assert!(warnings.is_empty());
    }
}
