//! Materialize only self-contained Nyanpasu v2 compositions from cached files.
use super::{
    ClientImportNote, ClientImportPlan, ClientProfilePlan, Mapping, ProfileSource, ReadContext,
    Value, extract_v2_source_file, get, get_str, get_string_or_number,
};
use crate::subscription::MAX_SUBSCRIPTION_BODY_BYTES;
use std::collections::{HashMap, HashSet};

type Result<T> = std::result::Result<T, &'static str>;

pub(super) fn append(
    ctx: &mut ReadContext<'_>,
    index: &Mapping,
    plan: &mut ClientImportPlan,
    current: Option<&str>,
) {
    let Some(items) = get(index, "items").and_then(Value::as_sequence) else {
        return;
    };
    let mut configs = HashMap::new();
    let mut seen = HashSet::new();
    let mut ambiguous = HashSet::new();
    let mut pending = Vec::new();
    for item in items.iter().filter_map(Value::as_mapping) {
        let Some(uid) = get_string_or_number(item, "uid") else {
            continue;
        };
        if !seen.insert(uid.clone()) {
            ambiguous.insert(uid);
            continue;
        }
        if !get_str(item, "type").is_some_and(|v| v.eq_ignore_ascii_case("config")) {
            continue;
        }
        let Some(cfg) = get(item, "config").and_then(Value::as_mapping) else {
            continue;
        };
        if get_str(cfg, "type").is_some_and(|v| v.eq_ignore_ascii_case("composition")) {
            pending.push((
                uid.clone(),
                get_str(item, "name").unwrap_or(&uid).to_owned(),
                cfg,
            ));
        }
        configs.insert(uid, cfg);
    }
    let mut existing = ctx.existing_profiles();
    let mut remaining = MAX_SUBSCRIPTION_BODY_BYTES;
    let mut output_limit = MAX_SUBSCRIPTION_BODY_BYTES;
    for (uid, name, cfg) in pending {
        let mut read = |id: &str| -> Result<Mapping> {
            if ambiguous.contains(id) {
                return Err("ambiguous source ID");
            }
            let source = configs.get(id).ok_or("missing source")?;
            if get_str(source, "type").unwrap_or("file") != "file" {
                return Err("nested composition");
            }
            plain(source)?;
            let src = get(source, "source")
                .and_then(Value::as_mapping)
                .ok_or("missing source")?;
            if !matches!(get_str(src, "type").unwrap_or("local"), "local" | "remote") {
                return Err("unknown source type");
            }
            let file = extract_v2_source_file(src).ok_or("missing cache file")?;
            if remaining == 0 {
                return Err("cache budget exceeded");
            }
            let raw = ctx
                .read_file_in_dir("profiles", &file)
                .ok_or("missing cache file")?;
            remaining = remaining
                .checked_sub(raw.len())
                .ok_or("cache budget exceeded")?;
            crate::client_import::validate_cached_profile_yaml(&raw).map_err(|_| "invalid cache")
        };
        let result = if ambiguous.contains(&uid) {
            Err("ambiguous composition ID")
        } else {
            compose(cfg, &mut read)
        };
        match result {
            Ok(yaml) if yaml.len() <= output_limit => {
                output_limit -= yaml.len();
                if existing.has_local_content(&yaml) {
                    ctx.notes
                        .push(ClientImportNote::ProfileAlreadyPresent { name });
                    continue;
                }
                ctx.notes.push(ClientImportNote::PartialMapping {
                    detail: format!("Nyanpasu composition `{name}` is a local snapshot without subscription refresh"),
                });
                plan.profiles.push(ClientProfilePlan {
                    current: current == Some(uid.as_str()),
                    source_id: uid,
                    name,
                    source: ProfileSource::Local,
                    yaml: Some(yaml),
                    merge_yaml: None,
                    script: None,
                    web_page_url: None,
                    updated_at_unix_secs: None,
                    usage: None,
                });
            }
            result => ctx.notes.push(ClientImportNote::PartialMapping {
                detail: format!(
                    "Nyanpasu composition `{name}` skipped ({})",
                    result.err().unwrap_or("snapshot budget exceeded")
                ),
            }),
        }
    }
}

fn plain(cfg: &Mapping) -> Result<()> {
    if get(cfg, "transforms").is_some_and(|v| !v.as_sequence().is_some_and(Vec::is_empty)) {
        return Err("scoped transforms");
    }
    Ok(())
}

fn name(proxy: &Value) -> Result<&str> {
    proxy
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.trim().is_empty())
        .ok_or("invalid node or group name")
}

fn compose(cfg: &Mapping, read: &mut impl FnMut(&str) -> Result<Mapping>) -> Result<String> {
    plain(cfg)?;
    if cfg.keys().any(|k| {
        !matches!(
            k.as_str(),
            Some("type" | "base" | "extend_proxies_from" | "transforms" | "duplicate_names")
        )
    }) {
        return Err("unknown composition options");
    }
    let drop_duplicates = match get(cfg, "duplicate_names").map(Value::as_str) {
        None | Some(Some("rename")) => false,
        Some(Some("drop")) => true,
        _ => return Err("unknown collision policy"),
    };
    let mut root = match get(cfg, "base") {
        None | Some(Value::Null) => Mapping::new(),
        Some(id) => read(id.as_str().ok_or("invalid base")?)?,
    };
    let mut nodes = match root.remove("proxies") {
        Some(Value::Sequence(nodes)) => nodes,
        None => Vec::new(),
        _ => return Err("invalid base nodes"),
    };
    let mut taken = HashMap::new();
    for (i, node) in nodes.iter().enumerate() {
        if taken.insert(name(node)?.to_owned(), Some(i)).is_some() {
            return Err("duplicate base name");
        }
    }
    if let Some(groups) = get(&root, "proxy-groups") {
        for group in groups.as_sequence().ok_or("invalid groups")? {
            if taken.insert(name(group)?.to_owned(), None).is_some() {
                return Err("ambiguous group name");
            }
        }
    }
    let members = get(cfg, "extend_proxies_from")
        .and_then(Value::as_sequence)
        .ok_or("missing member list")?;
    if members.is_empty() || members.len() > 64 {
        return Err("invalid member count");
    }
    let mut next = HashMap::new();
    for member in members {
        let (id, prefix) = match member {
            Value::String(id) => (id.as_str(), ""),
            Value::Mapping(m)
                if m.keys()
                    .all(|k| matches!(k.as_str(), Some("profile" | "prefix"))) =>
            {
                let prefix = match get(m, "prefix") {
                    None | Some(Value::Null) => "",
                    Some(v) => v.as_str().ok_or("invalid prefix")?,
                };
                (get_str(m, "profile").ok_or("missing member ID")?, prefix)
            }
            _ => return Err("unknown member options"),
        };
        if prefix.len() > 128 {
            return Err("prefix too long");
        }
        let Some(Value::Sequence(extra)) = read(id)?.remove("proxies") else {
            return Err("missing member nodes");
        };
        for mut node in extra {
            if node.get("dialer-proxy").is_some() {
                return Err("member references another proxy");
            }
            let raw = name(&node)?;
            if raw.len() > 1024 || nodes.len() >= 50000 {
                return Err("node limit exceeded");
            }
            let mut key = format!("{prefix}{raw}");
            node["name"] = Value::String(key.clone());
            if let Some(owner) = taken.get(&key) {
                if drop_duplicates || owner.is_some_and(|i| nodes[i] == node) {
                    continue;
                }
                let n = next.entry(key.clone()).or_insert(2usize);
                while taken.contains_key(&format!("{key} {n}")) {
                    *n += 1
                }
                key = format!("{key} {n}");
                node["name"] = Value::String(key.clone());
            }
            taken.insert(key, Some(nodes.len()));
            nodes.push(node);
        }
    }
    if nodes.is_empty() {
        return Err("empty composition");
    }
    root.insert(Value::String("proxies".into()), Value::Sequence(nodes));
    serde_yaml_ng::to_string(&root).map_err(|_| "invalid snapshot")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_seed_and_unsupported_dependencies() {
        let mut read = |_: &str| {
            Ok(serde_yaml_ng::from_str::<Mapping>("proxies: [{name: A, type: direct}]").unwrap())
        };
        let mut snapshot = |extra: &str| {
            let input = format!("type: composition\nextend_proxies_from: [one]\n{extra}");
            compose(&serde_yaml_ng::from_str(&input).unwrap(), &mut read)
        };
        assert!(snapshot("").unwrap().contains("name: A"));
        assert!(snapshot("transforms: [script]").is_err());
        assert!(snapshot("duplicate_names: replace").is_err());
        assert!(snapshot("unsupported: true").is_err());
        let input =
            serde_yaml_ng::from_str("type: composition\nextend_proxies_from: [one]").unwrap();
        let mut with_dialer = |_: &str| {
            Ok(
                serde_yaml_ng::from_str("proxies: [{name: A, type: direct, dialer-proxy: B}]")
                    .unwrap(),
            )
        };
        assert!(compose(&input, &mut with_dialer).is_err());
    }
}
