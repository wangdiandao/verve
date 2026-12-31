use super::*;
use std::collections::BTreeMap;

fn namespace(section: Section) -> Section {
    if matches!(section, Groups | Chains) {
        Nodes
    } else {
        section
    }
}
type Visit<'a> = dyn FnMut(Section, &str, Section, &mut String) + 'a;

fn rules(value: &mut Value, owner: &str, visit: &mut Visit<'_>) {
    let Some(list) = value.as_sequence_mut() else {
        return;
    };
    for (i, v) in list.iter_mut().enumerate() {
        let Value::String(rule) = v else {
            continue;
        };
        let Ok(mut fields) = split_rule(rule) else {
            continue;
        };
        let original = fields.clone();
        let source = format!("{owner}[{}]", i + 1);
        if fields[0].1.trim() == "SUB-RULE" {
            visit(Rules, &source, Rules, &mut fields[2].1);
        } else {
            visit(Rules, &source, Nodes, &mut fields[2].1);
        }
        let mut set = fields[0].1.trim() == "RULE-SET";
        let mut tokens = Vec::new();
        for token in fields[1].1.split(',') {
            let mut out = token.to_string();
            if set {
                let mut name = token.trim().trim_end_matches(')').trim().to_owned();
                let original = name.clone();
                visit(Rules, &source, RuleProviders, &mut name);
                if name != original {
                    out = token.replacen(&original, &name, 1);
                }
            }
            set = matches!(fields[0].1.trim(), "AND" | "OR" | "NOT" | "SUB-RULE")
                && token.trim().starts_with('(')
                && token.trim().trim_start_matches('(') == "RULE-SET";
            tokens.push(out);
        }
        fields[1].1 = tokens.join(",");
        if fields == original {
            continue;
        }
        *rule = fields
            .into_iter()
            .map(|p| p.1)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(",");
    }
}

fn visit_all(root: &mut Mapping, mut visit: impl FnMut(Section, &str, Section, &mut String)) {
    for s in SECTIONS {
        let Some(value) = root.get_mut(s.key()) else {
            continue;
        };
        if s == Rules {
            rules(value, "rules", &mut visit);
            continue;
        }
        if let Some(list) = value.as_sequence_mut() {
            for row in list {
                let Some(owner) = row.get("name").and_then(Value::as_str).map(str::to_owned) else {
                    continue;
                };
                if let Some(Value::String(target)) = row.get_mut("dialer-proxy") {
                    visit(s, &owner, Nodes, target);
                }
                if s == Chains
                    && let Some(seq) = row.get_mut("hops").and_then(Value::as_sequence_mut)
                {
                    for item in seq {
                        if let Value::String(target) = item {
                            visit(s, &owner, Nodes, target);
                        }
                    }
                }
                if s == Groups {
                    for (key, kind) in [("proxies", Nodes), ("use", ProxyProviders)] {
                        if let Some(seq) = row.get_mut(key).and_then(Value::as_sequence_mut) {
                            for v in seq {
                                if let Value::String(t) = v {
                                    visit(s, &owner, kind, t);
                                }
                            }
                        }
                    }
                }
            }
        } else if let Some(map) = value.as_mapping_mut() {
            for (key, row) in map.iter_mut() {
                let Some(owner) = key.as_str() else {
                    continue;
                };
                if let Some(Value::String(t)) = row.get_mut("proxy") {
                    visit(s, owner, Nodes, t);
                }
                if let Some(Value::String(t)) = row
                    .get_mut("override")
                    .and_then(|v| v.get_mut("dialer-proxy"))
                {
                    visit(s, owner, Nodes, t);
                }
                if let Some(nodes) = row.get_mut("payload").and_then(Value::as_sequence_mut) {
                    for node in nodes {
                        if let Some(Value::String(t)) = node.get_mut("dialer-proxy") {
                            visit(s, owner, Nodes, t);
                        }
                    }
                }
            }
        }
    }
    for key in ["listeners", "tunnels"] {
        if let Some(entries) = root.get_mut(key).and_then(Value::as_sequence_mut) {
            for (index, entry) in entries.iter_mut().enumerate() {
                if let Some(Value::String(proxy)) = entry.get_mut("proxy") {
                    visit(Rules, &format!("{key}[{}]", index + 1), Nodes, proxy);
                }
            }
        }
    }
    if let Some(map) = root.get_mut("sub-rules").and_then(Value::as_mapping_mut) {
        for (key, value) in map.iter_mut() {
            rules(value, key.as_str().unwrap_or("sub-rules"), &mut visit);
        }
    }
}

pub(super) fn rename(root: &mut Mapping, s: Section, old: &str, new: &str) {
    visit_all(root, |_, _, kind, target| {
        if kind == namespace(s) && target.trim() == old {
            *target = new.into();
        }
    });
}

pub(super) fn check(root: &Mapping) -> Result<BTreeSet<String>, Error> {
    let mut names = BTreeSet::new();
    if let Some(sub) = root.get("sub-rules").and_then(Value::as_mapping) {
        names.extend(
            sub.keys()
                .filter_map(Value::as_str)
                .map(|key| (Rules, key.to_owned())),
        );
    }
    for name in BUILTINS {
        names.insert((Nodes, name.to_owned()));
    }
    for section in SECTIONS.into_iter().filter(|s| *s != Rules) {
        for item in rows(root, section)? {
            if !names.insert((namespace(section), item.name.clone())) {
                return Err(Error::Duplicate(item.name));
            }
        }
    }
    let mut edges = BTreeMap::<_, Vec<_>>::new();
    let mut incoming = BTreeMap::new();
    let mut issues = BTreeSet::new();
    if let Some(chains) = root.get(crate::chains::KEY).and_then(Value::as_sequence) {
        let sources = rows(root, Nodes)?
            .into_iter()
            .filter(|row| eligible_source(&row.value))
            .map(|row| row.name)
            .collect::<BTreeSet<_>>();
        if chains.len() > crate::chains::MAX_CHAINS {
            return Err(Error::Invalid(crate::chains::KEY.into()));
        }
        for value in chains {
            let chain: crate::chains::Chain = serde_yaml_ng::from_value(value.clone())
                .map_err(|_| Error::Invalid("hops".into()))?;
            if let Err(problem) = chain.validate(|node| sources.contains(node)) {
                issues.insert(problem);
            }
        }
    }
    visit_all(&mut root.clone(), |owner_kind, owner, kind, target| {
        let key = (kind, target.trim().to_string());
        if !names.contains(&key) {
            issues.insert(format!("{owner} → {target}"));
        } else if owner_kind != Rules {
            let source = (namespace(owner_kind), owner.to_string());
            incoming.entry(source.clone()).or_insert(0usize);
            *incoming.entry(key.clone()).or_default() += 1;
            edges.entry(source).or_default().push(key);
        }
    });
    let mut queue = incoming
        .iter()
        .filter(|(_, n)| **n == 0)
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    while let Some(key) = queue.pop() {
        if let Some(targets) = edges.remove(&key) {
            for target in targets {
                if let Some(count) = incoming.get_mut(&target) {
                    *count -= 1;
                    if *count == 0 {
                        queue.push(target);
                    }
                }
            }
        }
    }
    if let Some((_, name)) = edges.keys().next() {
        return Err(Error::Cycle(name.clone()));
    }
    Ok(issues)
}
