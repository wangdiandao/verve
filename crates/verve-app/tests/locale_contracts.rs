//! Validate the source catalogs before locale fallback can mask missing translations.

use std::collections::{BTreeMap, BTreeSet};

use serde_yaml_ng::{Mapping, Value};

type Catalog = BTreeMap<String, BTreeSet<String>>;

fn variables(path: &str, text: &str) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    let mut rest = text;
    while let Some((_, tail)) = rest.split_once("%{") {
        let (name, after) = tail
            .split_once('}')
            .ok_or_else(|| format!("{path}: unclosed placeholder"))?;
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!("{path}: invalid placeholder {name:?}"));
        }
        names.insert(name.to_owned());
        rest = after;
    }
    // TrayDynamicMenu::format_omitted_label performs its own substitution.
    if path == "tray.omitted_items" && (!names.is_empty() || !text.contains("{count}")) {
        return Err(format!("{path}: expected native {{count}} template"));
    }
    Ok(names)
}

fn collect(entries: &Mapping, parent: &str, catalog: &mut Catalog) -> Result<(), String> {
    for (key, value) in entries {
        let name = key
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("{parent}: invalid key {key:?}"))?;
        let path = format!("{parent}{name}");
        match value {
            Value::Mapping(children) if !children.is_empty() => {
                collect(children, &format!("{path}."), catalog)?;
            }
            Value::String(text) if !text.trim().is_empty() => {
                let names = variables(&path, text)?;
                if catalog.insert(path.clone(), names).is_some() {
                    return Err(format!("{path}: duplicate translation path"));
                }
            }
            _ => {
                return Err(format!(
                    "{path}: expected a nonblank string or nonempty mapping"
                ));
            }
        }
    }
    Ok(())
}

fn catalog(raw: &str) -> Result<Catalog, String> {
    let mut root: Mapping = serde_yaml_ng::from_str(raw).map_err(|e| e.to_string())?;
    if root.remove("_version").and_then(|v| v.as_u64()) != Some(1) {
        return Err("expected _version: 1".into());
    }
    let mut catalog = Catalog::new();
    collect(&root, "", &mut catalog)?;
    if catalog.is_empty() {
        return Err("empty catalog".into());
    }
    Ok(catalog)
}

fn differences(en: &Catalog, zh: &Catalog) -> Vec<String> {
    let keys: BTreeSet<_> = en.keys().chain(zh.keys()).collect();
    keys.into_iter()
        .filter_map(|key| match (en.get(key), zh.get(key)) {
            (None, _) => Some(format!("{key}: missing in en-US")),
            (_, None) => Some(format!("{key}: missing in zh-CN")),
            (Some(a), Some(b)) if a != b => Some(format!("{key}: en-US {a:?}, zh-CN {b:?}")),
            _ => None,
        })
        .collect()
}

#[test]
fn both_catalogs_have_matching_keys_and_variables() {
    let en = catalog(include_str!("../locales/en-US.yml")).expect("en-US.yml");
    let zh = catalog(include_str!("../locales/zh-CN.yml")).expect("zh-CN.yml");
    let drift = differences(&en, &zh);
    assert!(drift.is_empty(), "{}", drift.join("\n"));
}

#[test]
fn rejects_malformed_yaml_duplicate_paths_and_invalid_entries() {
    for input in [
        "key: [",
        "key: first\nkey: second",
        "a: {b: first}\na.b: second",
        "group: {}",
        "key: '   '",
        "key: null",
        "key: false",
        "key: [text]",
        "1: text",
        "key: '%{}'",
        "key: '%{unclosed'",
        "key: '%{bad name}'",
        "tray: {omitted_items: '%{count} more'}",
        "tray: {omitted_items: 'more'}",
    ] {
        assert!(
            catalog(&format!("_version: 1\n{input}")).is_err(),
            "{input}"
        );
    }
}

#[test]
fn detects_drift_and_accepts_reordered_or_repeated_variables() {
    let en =
        catalog("_version: 1\nonly_en: x\nlabel: |\n  %{a}: %{b}\nerror: '%{reason}'").unwrap();
    let zh =
        catalog("_version: 1\nonly_zh: y\nlabel: '%{b}, %{a}, %{b}'\nerror: '%{detail}'").unwrap();
    assert_eq!(
        differences(&en, &zh),
        [
            "error: en-US {\"reason\"}, zh-CN {\"detail\"}",
            "only_en: missing in zh-CN",
            "only_zh: missing in en-US",
        ]
    );
}
