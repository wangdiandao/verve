//! Source permissions are applied before user overrides and never mutate the downloaded file.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::merge::parse_yaml_object_with_warnings;
use crate::trial::canonical_json;
use crate::{CompileDiagnostic, StageLog};

/// Approval for this source, loaded from local state by the coordinator.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum InboundPolicy {
    /// User-authored profile or an explicit local test.
    #[default]
    Local,
    /// Only the previously reviewed inbound scope may pass through from this subscription.
    Remote {
        /// Canonical digest bound to the current profile ID and URL, if present.
        approved: Option<String>,
    },
}

/// A bounded, credential-free summary of extra inbound declarations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundScope {
    /// Number of entries under `listeners`.
    pub listeners: usize,
    /// Number of entries under `tunnels`.
    pub tunnels: usize,
    /// Stable when unrelated keys, comments or mapping order change.
    pub digest: String,
}

impl InboundScope {
    /// Inspect the same bounded YAML representation as the compiler.
    pub fn inspect(raw: &str) -> Result<Option<Self>, CompileDiagnostic> {
        Ok(parse_yaml_object_with_warnings(raw, "parse", false)?
            .and_then(|source| Self::from_map(&source.map)))
    }

    fn from_map(root: &Map<String, Value>) -> Option<Self> {
        let count = |key: &str| match root.get(key) {
            Some(Value::Array(values)) => values.len(),
            None | Some(Value::Null) => 0,
            Some(_) => 1,
        };
        let listeners = count("listeners");
        let tunnels = count("tunnels");
        if listeners == 0 && tunnels == 0 {
            return None;
        }
        let mut hasher = Sha256::new();
        for key in ["listeners", "tunnels"] {
            let encoded = canonical_json(root.get(key).unwrap_or(&Value::Null));
            hasher.update((encoded.len() as u64).to_le_bytes());
            hasher.update(encoded.as_bytes());
        }
        let mut digest = String::with_capacity(64);
        for byte in hasher.finalize() {
            use std::fmt::Write as _;
            let _ = write!(digest, "{byte:02x}");
        }
        Some(Self {
            listeners,
            tunnels,
            digest,
        })
    }
}

impl InboundPolicy {
    pub(crate) fn filter(&self, root: &mut Map<String, Value>, logs: &mut Vec<StageLog>) {
        let Self::Remote { approved } = self else {
            return;
        };
        let Some(scope) = InboundScope::from_map(root) else {
            return;
        };
        if approved.as_ref() == Some(&scope.digest) {
            return;
        }
        root.remove("listeners");
        root.remove("tunnels");
        logs.push(StageLog::warning(
            "inbound-policy",
            format!(
                "Pending device approval: {} listeners, {} tunnels",
                scope.listeners, scope.tunnels
            ),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const RAW: &str = "listeners: [{name: local, port: 8080, type: http}]\ntunnels: ['tcp,127.0.0.1:8081,localhost:8082,DIRECT']\n";

    #[test]
    fn digest_ignores_unrelated_changes_and_map_order_but_checks_both_inbound_fields() {
        let scope = InboundScope::inspect(RAW).unwrap().unwrap();
        assert_eq!((scope.listeners, scope.tunnels), (1, 1));
        let reordered = format!(
            "mode: global\n{}",
            RAW.replace("name: local, port: 8080", "port: 8080, name: local")
        );
        assert_eq!(
            InboundScope::inspect(&reordered).unwrap(),
            Some(scope.clone())
        );
        for modified in [RAW.replace("8080", "8090"), RAW.replace("8081", "8091")] {
            assert_ne!(
                InboundScope::inspect(&modified).unwrap().unwrap().digest,
                scope.digest
            );
        }
        assert!(
            InboundScope::inspect("listeners: []\ntunnels: null")
                .unwrap()
                .is_none()
        );
    }
}
