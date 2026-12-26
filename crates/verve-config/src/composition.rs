//! Source bindings persisted with a base profile.
use crate::{ConfigError, SyncableConfig};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
/// A raw profile with ordered node and provider selections.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSource {
    /// Stable profile identifier.
    pub profile_id: String,
    /// Nodes in append order.
    pub nodes: Vec<NodeSelection>,
    /// Inline providers appended to destination groups via use.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<NodeSelection>,
    /// Expose the raw proxy list under a stable provider name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all_nodes: Option<NodeSelection>,
}

/// A node or inline provider binding. Only dialer nodes can omit destination groups.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSelection {
    /// Name in the original profile.
    pub name: String,
    /// Stable final name, or the original when omitted.
    pub alias: Option<String>,
    /// Existing base groups to extend.
    pub groups: Vec<String>,
}

impl NodeSource {
    /// Whether this source contributes no bindings.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.providers.is_empty() && self.all_nodes.is_none()
    }
}

impl SyncableConfig {
    /// Return profiles whose composition requires this raw source.
    pub fn dependents_of<'a>(&'a self, source: &'a str) -> impl Iterator<Item = &'a str> {
        self.profile_node_sources
            .iter()
            .filter_map(move |(id, list)| {
                list.iter()
                    .any(|s| s.profile_id == source)
                    .then_some(id.as_str())
            })
    }

    /// Check structural dependencies without reading profile files.
    pub fn validate_node_sources(&self) -> Result<(), ConfigError> {
        let ids: HashSet<_> = self.profiles.iter().map(|p| p.id.as_str()).collect();
        for (base, sources) in &self.profile_node_sources {
            let invalid = |reason: &str| ConfigError::InvalidField {
                field: "profile_node_sources",
                value: base.clone(),
                reason: reason.into(),
            };
            if !ids.contains(base.as_str()) || sources.is_empty() {
                return Err(invalid("missing base profile or sources"));
            }
            let mut seen = HashSet::new();
            for source in sources {
                let id = source.profile_id.as_str();
                if !ids.contains(id)
                    || !seen.insert(id)
                    || self.profile_node_sources.contains_key(id)
                    || source.is_empty()
                {
                    return Err(invalid("missing, repeated, empty or nested source"));
                }
            }
        }
        Ok(())
    }
}
