//! Select nodes before applying the base profile's override pipeline.

use crate::merge::{BUILTIN_OUTBOUNDS, entry_name, parse_yaml_object_with_warnings, scalar_name};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use thiserror::Error;

pub use verve_config::composition::{NodeSelection, NodeSource};

/// Names available in the raw profile before overrides. Contains no connection parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeInventory {
    /// Selectable raw nodes in source order.
    pub nodes: Vec<String>,
    /// Existing policy groups in source order.
    pub groups: Vec<String>,
}

/// Read only the identifiers needed by the selection UI.
pub fn inventory(id: &str, raw: &str) -> Result<NodeInventory, CompositionError> {
    let doc = parse(id, raw)?;
    let read = |key: &str| {
        doc.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(entry_name)
            .collect()
    };
    Ok(NodeInventory {
        nodes: read("proxies"),
        groups: read("proxy-groups"),
    })
}

/// A base YAML candidate and provenance of imported nodes by final name.
pub struct Composition {
    /// Candidate for the normal compile pipeline.
    pub yaml: String,
    /// Imported name to source binding.
    pub origins: BTreeMap<String, NodeOrigin>,
}

/// Original binding before aliasing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeOrigin {
    /// Profile ID.
    pub profile_id: String,
    /// Source node name.
    pub name: String,
}

/// Composition failures contain identifiers only, never the source document.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CompositionError {
    /// A required source is unavailable.
    #[error("missing profile {0}")]
    MissingProfile(String),
    /// Invalid or ambiguous profile data.
    #[error("invalid profile {0}")]
    InvalidProfile(String),
    /// A source was supplied twice or references the base.
    #[error("duplicate profile {0}")]
    DuplicateProfile(String),
    /// A selected name or dialer is unavailable.
    #[error("missing node {name} in {profile}")]
    MissingNode {
        /// Source ID.
        profile: String,
        /// Original name.
        name: String,
    },
    /// A name is ambiguous or reserved.
    #[error("conflicting outbound {0}")]
    Conflict(String),
    /// A destination group is missing or malformed.
    #[error("invalid destination group {0}")]
    InvalidGroup(String),
    /// A dialer chain is cyclic.
    #[error("dialer cycle at {0}")]
    Cycle(String),
    /// Cannot encode the resulting document.
    #[error("cannot encode composition")]
    Encoding,
}

use CompositionError as ErrorKind;

fn parse(id: &str, raw: &str) -> Result<Map<String, Value>, CompositionError> {
    parse_yaml_object_with_warnings(raw, "composition", false)
        .ok()
        .flatten()
        .filter(|doc| doc.warnings.is_empty())
        .map(|doc| doc.map)
        .ok_or_else(|| ErrorKind::InvalidProfile(id.to_owned()))
}

fn builtin(name: &str) -> bool {
    BUILTIN_OUTBOUNDS
        .iter()
        .any(|b| b.eq_ignore_ascii_case(name))
}

fn reserve(names: &mut HashSet<String>, name: &str) -> Result<(), CompositionError> {
    if name.trim().is_empty()
        || name.trim() != name
        || builtin(name)
        || name.eq_ignore_ascii_case("GLOBAL")
        || !names.insert(name.to_owned())
    {
        return Err(ErrorKind::Conflict(name.to_owned()));
    }
    Ok(())
}

fn validate_chains(edges: &HashMap<String, String>) -> Result<(), CompositionError> {
    let mut done = HashSet::new();
    for start in edges.keys() {
        if done.contains(start) {
            continue;
        }
        let mut path = HashSet::new();
        let mut current = start;
        while let Some(next) = edges.get(current) {
            if done.contains(current) {
                break;
            }
            if !path.insert(current) {
                return Err(ErrorKind::Cycle(current.clone()));
            }
            current = next;
        }
        done.extend(path);
    }
    Ok(())
}

struct Destination {
    index: usize,
    members: HashSet<String>,
}

fn append_member(
    base: &mut Map<String, Value>,
    groups: &mut HashMap<String, Destination>,
    group: &str,
    name: &str,
) -> Result<(), CompositionError> {
    let invalid = || ErrorKind::InvalidGroup(group.into());
    let target = groups.get_mut(group).ok_or_else(invalid)?;
    if !target.members.insert(name.to_owned()) {
        return Err(invalid());
    }
    base["proxy-groups"][target.index]
        .as_object_mut()
        .ok_or_else(invalid)?
        .entry("proxies")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(invalid)?
        .push(Value::String(name.into()));
    Ok(())
}

fn source_nodes(
    mut doc: Map<String, Value>,
    selected: &HashMap<&str, &str>,
) -> Result<HashMap<String, Value>, CompositionError> {
    let mut available = HashMap::new();
    for key in ["proxies", "proxy-groups"] {
        if let Some(Value::Array(nodes)) = doc.remove(key) {
            for node in nodes {
                if let Some(name) = entry_name(&node)
                    && selected.contains_key(name.as_str())
                    && (key == "proxy-groups" || available.insert(name.clone(), node).is_some())
                {
                    return Err(ErrorKind::Conflict(name));
                }
            }
        }
    }
    Ok(available)
}

/// Append only explicitly selected nodes to a base profile, preserving base settings.
///
/// The resolver supplies raw snapshots, never scripts or compiled compositions.
/// No input is mutated and no candidate is returned on a binding failure.
pub fn compose_nodes<'a>(
    base_id: &str,
    base_yaml: &str,
    sources: &[NodeSource],
    mut resolve: impl FnMut(&str) -> Option<&'a str>,
) -> Result<Composition, CompositionError> {
    if base_id.trim().is_empty() {
        return Err(ErrorKind::InvalidProfile(base_id.into()));
    }
    let mut base = parse(base_id, base_yaml)?;
    let invalid_base = || ErrorKind::InvalidProfile(base_id.to_owned());
    let mut names = HashSet::new();
    let mut groups = HashMap::new();
    for key in ["proxies", "proxy-groups"] {
        if let Some(list) = base.get(key) {
            for (index, item) in list.as_array().ok_or_else(invalid_base)?.iter().enumerate() {
                let name = entry_name(item).ok_or_else(invalid_base)?;
                reserve(&mut names, &name)?;
                if key == "proxy-groups" {
                    let members = item
                        .get("proxies")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(scalar_name)
                        .collect();
                    groups.insert(name, Destination { index, members });
                }
            }
        }
    }
    let mut ids = HashSet::from([base_id]);
    let mut origins = BTreeMap::new();
    for source in sources {
        let id = source.profile_id.as_str();
        if !ids.insert(id) {
            return Err(ErrorKind::DuplicateProfile(id.into()));
        }
        if id.trim().is_empty() || source.nodes.is_empty() {
            return Err(ErrorKind::InvalidProfile(id.into()));
        }
        let raw = resolve(id).ok_or_else(|| ErrorKind::MissingProfile(id.into()))?;
        let doc = parse(id, raw)?;
        let mut selected = HashMap::new();
        for node in &source.nodes {
            let name = node.alias.as_deref().unwrap_or(&node.name);
            reserve(&mut names, name)?;
            if selected.insert(node.name.as_str(), name).is_some()
                || builtin(&node.name)
                || node.name.trim().is_empty()
            {
                return Err(ErrorKind::Conflict(node.name.clone()));
            }
        }
        let mut available = source_nodes(doc, &selected)?;
        let mut edges = HashMap::new();
        let missing = |name: &str| ErrorKind::MissingNode {
            profile: id.into(),
            name: name.into(),
        };
        for binding in &source.nodes {
            let mut node = available
                .remove(&binding.name)
                .ok_or_else(|| missing(&binding.name))?;
            let name = selected[binding.name.as_str()];
            node["name"] = Value::String(name.into());
            if let Some(value) = node.get_mut("dialer-proxy") {
                let dialer =
                    scalar_name(value).ok_or_else(|| ErrorKind::InvalidProfile(id.into()))?;
                if !builtin(&dialer) {
                    let target = *selected
                        .get(dialer.as_str())
                        .ok_or_else(|| missing(&dialer))?;
                    edges.insert(name.to_owned(), target.to_owned());
                    *value = Value::String(target.into());
                }
            }
            for group in &binding.groups {
                append_member(&mut base, &mut groups, group, name)?;
            }
            base.entry("proxies")
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or_else(invalid_base)?
                .push(node);
            origins.insert(
                name.into(),
                NodeOrigin {
                    profile_id: id.into(),
                    name: binding.name.clone(),
                },
            );
        }
        validate_chains(&edges)?;
    }
    Ok(Composition {
        yaml: serde_yaml_ng::to_string(&base).map_err(|_| ErrorKind::Encoding)?,
        origins,
    })
}
