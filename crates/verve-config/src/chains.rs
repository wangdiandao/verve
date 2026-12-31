//! Named routes over independent, statically declared proxy nodes.
use serde::Deserialize;
use std::collections::BTreeSet;

/// Profile extension consumed by the compiler.
pub const KEY: &str = "x-verve-chains";
/// Bound the number of generated outbounds per profile.
pub const MAX_CHAINS: usize = 64;
/// Bound the length of one route.
pub const MAX_HOPS: usize = 8;

/// Source references in connection order.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chain {
    /// Public outbound.
    pub name: String,
    /// Entry first, exit last.
    pub hops: Vec<String>,
}

/// Only independent static nodes can be copied without inheriting another path.
pub fn eligible(ty: Option<&str>, dialer: bool) -> bool {
    matches!(ty,Some(t) if !matches!(t,""|"direct"|"reject"|"pass"|"dns"|"compatible")) && !dialer
}

impl Chain {
    /// Check identity, length and source resolution in the caller's snapshot.
    pub fn validate(&self, mut available: impl FnMut(&str) -> bool) -> Result<(), String> {
        if self.name.is_empty()
            || self.name.trim() != self.name
            || self.name.contains([',', '\n', '\r'])
            || super::visual::BUILTINS
                .into_iter()
                .chain(["GLOBAL"])
                .any(|reserved| reserved.eq_ignore_ascii_case(&self.name))
        {
            return Err(format!("name · {}", self.name));
        }
        if !(2..=MAX_HOPS).contains(&self.hops.len()) {
            return Err(format!("{} · 2–{MAX_HOPS}", self.name));
        }
        let mut seen = BTreeSet::new();
        for node in &self.hops {
            if node == &self.name
                || node.is_empty()
                || node.trim() != node
                || node.contains([',', '\n', '\r'])
                || !seen.insert(node)
                || !available(node)
            {
                return Err(format!("{} → {node}", self.name));
            }
        }
        Ok(())
    }
}
