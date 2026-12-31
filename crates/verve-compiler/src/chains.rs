//! Expand profile routes once, after overrides and before outbound normalization.
use crate::merge::{BUILTIN_OUTBOUNDS, entry_name};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use verve_config::chains::{Chain, KEY, MAX_CHAINS, eligible};

pub(crate) fn expand(root: &mut Map<String, Value>) -> Result<(), String> {
    let Some(raw) = root.remove(KEY) else {
        return Ok(());
    };
    let routes: Vec<Chain> =
        serde_json::from_value(raw).map_err(|_| format!("{KEY}: invalid name or hops"))?;
    if routes.is_empty() {
        return Ok(());
    }
    if routes.len() > MAX_CHAINS {
        return Err(format!("{KEY}: maximum {MAX_CHAINS}"));
    }
    let nodes = root
        .get("proxies")
        .and_then(Value::as_array)
        .ok_or("missing static proxies")?;
    let mut sources = HashMap::new();
    let mut names = HashSet::new();
    let mut global = vec!["DIRECT".to_owned(), "REJECT".to_owned()];
    for node in nodes {
        let Some(name) = entry_name(node) else {
            continue;
        };
        if BUILTIN_OUTBOUNDS
            .iter()
            .any(|builtin| name.eq_ignore_ascii_case(builtin))
        {
            continue;
        }
        if !names.insert(name.clone()) {
            return Err(format!("duplicate outbound: {name}"));
        }
        global.push(name.clone());
        if eligible(
            node.get("type").and_then(Value::as_str),
            node.get("dialer-proxy").is_some(),
        ) {
            sources.insert(name, node);
        }
    }
    let groups = root
        .get("proxy-groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for name in groups.filter_map(entry_name) {
        if !names.insert(name.clone()) {
            return Err(format!("duplicate outbound: {name}"));
        }
        global.push(name);
    }
    let has_global = names.contains("GLOBAL");
    let mut budget = crate::merge::YamlBudget::new();
    let mut copies = Vec::new();
    let mut internal = Vec::new();
    for route in &routes {
        route.validate(|name| sources.contains_key(name))?;
        let digest = Sha256::digest(route.name.as_bytes());
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&digest[..8]);
        let tag = u64::from_be_bytes(bytes);
        let mut previous = None;
        for (i, hop) in route.hops.iter().enumerate() {
            let name = if i + 1 == route.hops.len() {
                global.push(route.name.clone());
                route.name.clone()
            } else {
                let id = format!("__verve_{tag:016x}_{i}");
                internal.push(id.clone());
                id
            };
            if !names.insert(name.clone()) {
                return Err(format!("duplicate outbound: {name}"));
            }
            budget.charge_copy(sources[hop])?;
            let mut node = sources[hop].clone();
            node["name"] = Value::String(name.clone());
            if let Some(upstream) = previous {
                node["dialer-proxy"] = Value::String(upstream);
            }
            previous = Some(name);
            copies.push(node);
        }
    }
    root.get_mut("proxies")
        .and_then(Value::as_array_mut)
        .ok_or("invalid proxies")?
        .extend(copies);
    let groups = root
        .entry("proxy-groups")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or("invalid proxy-groups")?;
    for group in groups.iter_mut() {
        if ["include-all", "include-all-proxies"]
            .iter()
            .any(|key| group.get(*key).and_then(Value::as_bool) == Some(true))
        {
            isolate(group, &routes, &internal)?;
            budget.charge(group["exclude-filter"].as_str().map_or(0, str::len))?;
        }
    }
    if !has_global {
        groups.push(json!({"name":"GLOBAL","type":"select","proxies":global}));
    }
    Ok(())
}

// Mihomo splits exclude-filter on backticks. Keep every existing expression intact.
fn isolate(group: &mut Value, routes: &[Chain], internal: &[String]) -> Result<(), String> {
    let explicit = group
        .get("proxies")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<HashSet<_>>();
    let mut excluded = internal.to_vec();
    for route in routes {
        if explicit.contains(route.name.as_str()) {
            continue;
        }
        let mut literal = String::new();
        for ch in route.name.chars() {
            match ch {
                '\u{60}' => literal.push_str("\\x60"),
                c if "\\.^$|?*+()[]{}".contains(c) => {
                    literal.push('\\');
                    literal.push(c);
                }
                c => literal.push(c),
            }
        }
        excluded.push(literal);
    }
    let mut pattern = match group.get("exclude-filter") {
        None => String::new(),
        Some(value) => value.as_str().ok_or("invalid exclude-filter")?.to_owned(),
    };
    if !pattern.is_empty() {
        pattern.push('\u{60}');
    }
    pattern.push_str(&format!("^(?:{})$", excluded.join("|")));
    group["exclude-filter"] = Value::String(pattern);
    Ok(())
}
