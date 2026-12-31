//! Typed edits on a raw profile draft. Only the workbench persists the result.
mod references;
use serde_yaml_ng::{Mapping, Value};
use std::collections::BTreeSet;

/// Editable top-level collections.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Nodes,
    Groups,
    Rules,
    ProxyProviders,
    RuleProviders,
    Chains,
}
use Section::*;
/// Display order in the editor.
pub const SECTIONS: [Section; 6] = [Nodes, Groups, Rules, ProxyProviders, RuleProviders, Chains];
pub(crate) const BUILTINS: [&str; 6] = [
    "DIRECT",
    "REJECT",
    "REJECT-DROP",
    "PASS",
    "PASS-RULE",
    "COMPATIBLE",
];

impl Section {
    /// Canonical YAML key.
    pub fn key(self) -> &'static str {
        match self {
            Chains => crate::chains::KEY,
            Nodes => "proxies",
            Groups => "proxy-groups",
            Rules => "rules",
            ProxyProviders => "proxy-providers",
            RuleProviders => "rule-providers",
        }
    }
    /// Maps use stable names rather than positional priority.
    pub fn provider(self) -> bool {
        matches!(self, ProxyProviders | RuleProviders)
    }
    fn fields(self) -> &'static [&'static str] {
        match self {
            Chains => &["name", "hops"],
            Nodes => &[
                "name",
                "type",
                "server",
                "port",
                "username",
                "password",
                "uuid",
                "cipher",
                "sni",
                "network",
                "dialer-proxy",
            ],
            Groups => &[
                "name", "type", "proxies", "use", "url", "interval", "filter",
            ],
            Rules => &["type", "payload", "policy", "options"],
            ProxyProviders => &["name", "type", "url", "path", "interval", "proxy", "filter"],
            RuleProviders => &[
                "name", "type", "behavior", "format", "url", "path", "interval", "proxy", "payload",
            ],
        }
    }
}

/// Form values share a stable schema with both the UI and headless clients.
pub type Fields = Vec<(String, String)>;
/// Rejected edits never modify the source draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unsupported,
    Invalid(String),
    Duplicate(String),
    Reference(String),
    InUse(String),
    Cycle(String),
    Stale,
}
/// Atomic draft edit.
pub enum Edit {
    Put(Option<usize>, Fields),
    Remove(usize),
    Move(usize, usize),
}

#[derive(Clone)]
struct Item {
    name: String,
    value: Value,
}

/// A parsed snapshot for one editor revision.
pub struct Document {
    raw: String,
    root: Mapping,
    rows: [Vec<Item>; SECTIONS.len()],
    issues: BTreeSet<String>,
}

fn rows(root: &Mapping, s: Section) -> Result<Vec<Item>, Error> {
    let Some(value) = root.get(s.key()) else {
        return Ok(vec![]);
    };
    if value.is_null() {
        return Ok(vec![]);
    }
    if s.provider() {
        value
            .as_mapping()
            .ok_or(Error::Unsupported)?
            .iter()
            .map(|(k, v)| {
                if !v.is_mapping() {
                    return Err(Error::Unsupported);
                }
                Ok(Item {
                    name: k.as_str().ok_or(Error::Unsupported)?.into(),
                    value: v.clone(),
                })
            })
            .collect()
    } else {
        value
            .as_sequence()
            .ok_or(Error::Unsupported)?
            .iter()
            .map(|v| {
                let name = if s == Rules {
                    v.as_str()
                } else {
                    v.get("name").and_then(Value::as_str)
                };
                Ok(Item {
                    name: name.ok_or(Error::Unsupported)?.into(),
                    value: v.clone(),
                })
            })
            .collect()
    }
}

fn split_rule(rule: &str) -> Result<Fields, Error> {
    let (ty, rest) = rule.split_once(',').ok_or(Error::Unsupported)?;
    let ty = ty.trim();
    let mut body = rest;
    while let Some((prefix, flag)) = body.rsplit_once(',')
        && matches!(flag.trim(), "no-resolve" | "src")
        && !matches!(ty, "MATCH" | "FINAL")
        && prefix.contains(',')
    {
        body = prefix;
    }
    let options = rest[body.len()..].trim_start_matches(',');
    let rest = body;
    let (payload, policy) = if matches!(ty, "MATCH" | "FINAL") {
        ("", rest)
    } else {
        rest.rsplit_once(',').ok_or(Error::Unsupported)?
    };
    Ok(["type", "payload", "policy", "options"]
        .into_iter()
        .zip([ty, payload, policy, options])
        .map(|(k, v)| (k.into(), v.into()))
        .collect())
}

fn display(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.contains(['\n', '\r']) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Sequence(v) => v
            .iter()
            .map(|e| e.as_str().filter(|s| !s.contains(['\n', '\r'])))
            .collect::<Option<Vec<_>>>()
            .map(|a| a.join(", ")),
        _ => None,
    }
}

fn eligible_source(v: &Value) -> bool {
    crate::chains::eligible(
        v.get("type").and_then(Value::as_str),
        v.get("dialer-proxy").is_some(),
    )
}

impl Document {
    /// Sources offered by the route picker.
    pub fn chain_sources(&self) -> impl Iterator<Item = &str> {
        self.rows[Nodes as usize]
            .iter()
            .filter(|row| eligible_source(&row.value) && !row.name.contains(','))
            .map(|r| r.name.as_str())
    }

    /// Parse without touching disk. Keep unrelated raw sections byte-for-byte.
    pub fn parse(raw: &str) -> Result<Self, Error> {
        if raw.len() > 8 * 1024 * 1024 {
            return Err(Error::Unsupported);
        }
        let root: Mapping = if raw.trim().is_empty() {
            Mapping::new()
        } else {
            serde_yaml_ng::from_str(raw).map_err(|_| Error::Unsupported)?
        };
        let mut lists = std::array::from_fn(|_| vec![]);
        for s in SECTIONS {
            lists[s as usize] = rows(&root, s)?;
        }
        let issues = references::check(&root)?;
        Ok(Self {
            raw: raw.into(),
            root,
            rows: lists,
            issues,
        })
    }
    /// Text corresponding to the current form.
    pub fn text(&self) -> &str {
        &self.raw
    }
    /// Missing references with their owner.
    pub fn issues(&self) -> impl Iterator<Item = &String> {
        self.issues.iter()
    }
    /// Object names or rule lines in effective source order.
    pub fn names(&self, s: Section) -> impl ExactSizeIterator<Item = &str> {
        self.rows[s as usize].iter().map(|r| r.name.as_str())
    }
    /// Prepare an editable form. Unknown and nested options stay in the source object.
    pub fn form(&self, s: Section, index: Option<usize>) -> Result<Fields, Error> {
        let row = index
            .map(|i| self.rows[s as usize].get(i).ok_or(Error::Stale))
            .transpose()?;
        if let Some(item) = row
            && s == Rules
        {
            return split_rule(&item.name);
        }
        let mut result = vec![];
        for &key in s.fields() {
            let value = if let Some(item) = row {
                if key == "name" {
                    item.name.clone()
                } else if let Some(val) = item.value.get(key) {
                    if key == "payload" && s == RuleProviders {
                        let Some(list) = val.as_sequence() else {
                            continue;
                        };
                        let Some(parts) =
                            list.iter().map(Value::as_str).collect::<Option<Vec<_>>>()
                        else {
                            continue;
                        };
                        parts.join(" | ")
                    } else if let Some(v) = display(val) {
                        v
                    } else {
                        continue;
                    }
                } else {
                    String::new()
                }
            } else {
                match (s, key) {
                    (Nodes, "type") => "socks5",
                    (Groups, "type") => "select",
                    (Rules, "type") => "DOMAIN-SUFFIX",
                    (Rules, "policy") => "DIRECT",
                    (_, "type") => "http",
                    (RuleProviders, "behavior") => "domain",
                    _ => "",
                }
                .into()
            };
            result.push((key.into(), value));
        }
        Ok(result)
    }

    /// Validate, propagate renames and reparse the result before returning the new draft.
    pub fn edit(&self, s: Section, edit: Edit) -> Result<Self, Error> {
        let removing = matches!(edit, Edit::Remove(_)) && s != Rules;
        let mut list = self.rows[s as usize].clone();
        let mut rename = None;
        match edit {
            Edit::Remove(i) => {
                if i >= list.len() {
                    return Err(Error::Stale);
                }
                list.remove(i);
            }
            Edit::Move(i, j) => {
                if s.provider() || i >= list.len() || j >= list.len() {
                    return Err(Error::Stale);
                }
                let row = list.remove(i);
                list.insert(j, row);
            }
            Edit::Put(index, values) => {
                let baseline = self.form(s, index)?;
                let item = make_item(s, index.map(|i| &list[i]), &baseline, &values)?;
                if s != Rules
                    && list
                        .iter()
                        .enumerate()
                        .any(|(i, v)| Some(i) != index && v.name == item.name)
                {
                    return Err(Error::Duplicate(item.name));
                }
                if let Some(i) = index {
                    if s != Rules && list[i].name != item.name {
                        rename = Some((list[i].name.clone(), item.name.clone()));
                    }
                    list[i] = item;
                } else if s == Rules {
                    let pos = list
                        .iter()
                        .position(|r| r.name.starts_with("MATCH,") || r.name.starts_with("FINAL,"))
                        .unwrap_or(list.len());
                    list.insert(pos, item);
                } else {
                    list.push(item);
                }
            }
        }
        let mut next = self.root.clone();
        let value = if s.provider() {
            Value::Mapping(
                list.into_iter()
                    .map(|r| (Value::String(r.name), r.value))
                    .collect(),
            )
        } else {
            Value::Sequence(list.into_iter().map(|r| r.value).collect())
        };
        next.insert(s.key().into(), value);
        if let Some((old, new)) = rename {
            references::rename(&mut next, s, &old, &new);
        }
        let issues = references::check(&next)?;
        if let Some(issue) = issues.difference(&self.issues).next() {
            return Err(if removing {
                Error::InUse(issue.clone())
            } else {
                Error::Reference(issue.clone())
            });
        }
        let text = patch(&self.raw, &self.root, &next)?;
        let doc = Self::parse(&text)?;
        if doc.root != next {
            return Err(Error::Unsupported);
        }
        Ok(doc)
    }
}

fn invalid(key: &str) -> Error {
    Error::Invalid(key.into())
}
fn make_item(
    s: Section,
    prior: Option<&Item>,
    baseline: &Fields,
    values: &Fields,
) -> Result<Item, Error> {
    if values
        .iter()
        .map(|p| &p.0)
        .ne(baseline.iter().map(|p| &p.0))
    {
        return Err(Error::Stale);
    }
    let get = |key: &str| {
        values
            .iter()
            .find(|p| p.0 == key)
            .map_or("", |p| p.1.trim())
    };
    let required = |key: &str| {
        if get(key).is_empty() {
            Err(invalid(key))
        } else {
            Ok(get(key))
        }
    };
    for (key, v) in values {
        if v.contains(['\r', '\n', '\0']) {
            return Err(invalid(key));
        }
    }
    let ty = if s == Chains {
        required("hops")?;
        "chain"
    } else {
        required("type")?
    };
    if ty.contains(',') {
        return Err(invalid("type"));
    }
    if s == Rules {
        let mut parts = vec![ty];
        if !matches!(ty, "MATCH" | "FINAL") {
            parts.push(required("payload")?);
        } else if !get("payload").is_empty() {
            return Err(invalid("payload"));
        }
        let policy = required("policy")?;
        if policy.contains(',') {
            return Err(invalid("policy"));
        }
        parts.push(policy);
        if !get("options").is_empty() {
            for flag in get("options").split(',').map(str::trim) {
                if !matches!(flag, "src" | "no-resolve") {
                    return Err(invalid("options"));
                }
                parts.push(flag);
            }
        }
        let name = parts.join(",");
        return Ok(Item {
            value: Value::String(name.clone()),
            name,
        });
    }
    let name = required("name")?.to_string();
    if name.contains(',') {
        return Err(invalid("name"));
    }
    let mut value = prior.map_or_else(|| Value::Mapping(Mapping::new()), |r| r.value.clone());
    let map = value.as_mapping_mut().ok_or(Error::Unsupported)?;
    for ((key, input), (_, old)) in values.iter().zip(baseline) {
        if (key == "name" && s.provider()) || (prior.is_some() && input == old) {
            continue;
        }
        let v = if key == "password" {
            input.as_str()
        } else {
            input.trim()
        };
        if v.is_empty() {
            map.remove(key.as_str());
            continue;
        }
        let item = match key.as_str() {
            "port" | "interval" => Value::from(
                v.parse::<u32>()
                    .ok()
                    .filter(|n| *n > 0 && (key != "port" || *n <= 65535))
                    .ok_or_else(|| invalid(key))?,
            ),
            "proxies" | "use" | "payload" | "hops" => {
                let list = v
                    .split(if key == "payload" { '|' } else { ',' })
                    .map(str::trim)
                    .map(|entry| {
                        if entry.is_empty() {
                            Err(invalid(key))
                        } else {
                            Ok(Value::String(entry.into()))
                        }
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Value::Sequence(list)
            }
            _ => Value::String(v.into()),
        };
        map.insert(key.clone().into(), item);
    }
    match s {
        Nodes if !matches!(ty, "direct" | "reject" | "pass" | "dns") => {
            required("server")?;
            if required("port")?.parse::<u16>().unwrap_or_default() == 0 {
                return Err(invalid("port"));
            }
        }
        Groups
            if get("proxies").is_empty()
                && get("use").is_empty()
                && ![
                    "include-all",
                    "include-all-proxies",
                    "include-all-providers",
                ]
                .iter()
                .any(|k| map.get(*k).and_then(Value::as_bool) == Some(true)) =>
        {
            return Err(invalid("proxies"));
        }
        ProxyProviders | RuleProviders => {
            if s == RuleProviders {
                required("behavior")?;
            }
            match ty {
                "http" => {
                    required("url")?;
                }
                "file" => {
                    required("path")?;
                }
                "inline" if map.contains_key("payload") => {}
                "inline" => return Err(invalid("payload")),
                _ => return Err(invalid("type")),
            }
        }
        _ => {}
    }
    Ok(Item { name, value })
}

fn patch(raw: &str, root: &Mapping, next: &Mapping) -> Result<String, Error> {
    let mut text = if raw.trim() == "{}" {
        String::new()
    } else {
        raw.to_owned()
    };
    for (key, value) in next {
        if root.get(key) == Some(value) {
            continue;
        }
        let name = key.as_str().ok_or(Error::Unsupported)?;
        let mut section = Mapping::new();
        section.insert(key.clone(), value.clone());
        let mut block = serde_yaml_ng::to_string(&section).map_err(|_| Error::Unsupported)?;
        let eol = if raw.contains("\r\n") { "\r\n" } else { "\n" };
        if eol != "\n" {
            block = block.replace('\n', eol);
        }
        let mut start = None;
        let mut end = 0;
        let mut offset = 0;
        for line in text.split_inclusive('\n') {
            if start.is_none() {
                if line.trim_end() == "..." {
                    break;
                }
                if line.split_once(':').is_some_and(|(k, _)| k == name) {
                    start = Some(offset);
                }
            } else if !line.starts_with([' ', '\t', '#'])
                && !line.trim().is_empty()
                && !line.starts_with("- ")
                && line.trim() != "-"
            {
                break;
            }
            offset += line.len();
            if !line.trim().is_empty() && !line.trim_start().starts_with('#') {
                end = offset;
            }
        }
        if let Some(start) = start {
            text.replace_range(start..end, &block);
        } else if root.contains_key(key) {
            return Err(Error::Unsupported);
        } else {
            if offset > 0 && !text[..offset].ends_with('\n') {
                block.insert_str(0, eol);
            }
            text.insert_str(offset, &block);
        }
    }
    Ok(text)
}
