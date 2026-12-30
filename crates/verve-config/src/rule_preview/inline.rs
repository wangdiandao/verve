//! Keep only bounded rule set matchers, never the rest of a provider's configuration.
use super::CompiledRules;
use serde_yaml_ng::{Mapping, Value};

pub(super) const MAX_BYTES: usize = 8192;
pub(super) const MAX_NODES: usize = 64;

impl CompiledRules {
    /// Extract the ordered rules and supported inline sets from a committed YAML mapping.
    pub fn from_mapping(profile_id: &str, root: &Mapping) -> Option<Self> {
        let rules = root
            .get("rules")?
            .as_sequence()?
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<_>>()?;
        let mut compiled = Self::new(profile_id, rules);
        let providers = root
            .get("rule-providers")
            .and_then(Value::as_mapping)
            .into_iter()
            .flatten()
            .filter_map(|(name, provider)| {
                let name = name.as_str()?;
                Some((name.to_owned(), matchers(provider)?))
            });
        for (name, entries) in providers {
            compiled.install(&name, entries);
        }
        Some(compiled)
    }
}

fn matchers(provider: &Value) -> Option<Vec<String>> {
    if provider.get("type")?.as_str()? != "inline" {
        return None;
    }
    let behavior = provider.get("behavior")?.as_str()?;
    normalize(
        behavior,
        provider.get("payload")?.as_sequence()?,
        MAX_NODES - 1,
        MAX_BYTES,
    )
}

impl CompiledRules {
    fn install(&mut self, name: &str, entries: Vec<String>) {
        if let Some(index) = super::index::Index::build(&entries) {
            self.indexes.insert(name.into(), std::sync::Arc::new(index));
        }
        if entries.len() <= 4096 {
            self.providers
                .insert(name.to_owned(), std::sync::Arc::new(entries));
        }
    }
    /// Attach a complete file or HTTP cache payload. Invalid members leave the reference opaque.
    pub fn add_cached_provider(&mut self, name: &str, behavior: &str, items: &[Value]) {
        self.providers.remove(name);
        self.indexes.remove(name);
        if let Some(entries) = normalize(behavior, items, super::MAX_INDEX_ENTRIES, 4 * 1024 * 1024)
        {
            self.install(name, entries);
        }
    }
}

fn normalize(
    behavior: &str,
    items: &[Value],
    limit: usize,
    mut bytes: usize,
) -> Option<Vec<String>> {
    if items.is_empty() || items.len() > limit {
        return None;
    }
    items
        .iter()
        .map(|v| {
            let raw = v.as_str()?.trim();
            if raw.is_empty()
                || raw.len() > MAX_BYTES
                || raw.len() > bytes
                || raw.contains(['\r', '\n'])
            {
                return None;
            }
            let matcher = match behavior {
                "domain" if !raw.contains([',', '/', ' ']) => match raw.strip_prefix("+.") {
                    Some(suffix) => format!("DOMAIN-SUFFIX,{suffix}"),
                    None => format!("DOMAIN,{raw}"),
                },
                "ipcidr" if !raw.contains(',') => format!("IP-CIDR,{raw}"),
                "classical" => raw.to_owned(),
                _ => return None,
            };
            bytes = bytes.checked_sub(matcher.len())?;
            Some(matcher)
        })
        .collect()
}
