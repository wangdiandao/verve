//! Keep only bounded inline matchers, never the rest of a provider's configuration.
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
        let inline = root
            .get("rule-providers")
            .and_then(Value::as_mapping)
            .into_iter()
            .flatten()
            .filter_map(|(name, provider)| {
                let name = name.as_str()?;
                Some((name.to_owned(), matchers(provider)?))
            })
            .collect();
        Some(Self {
            profile_id: profile_id.to_owned(),
            rules,
            inline,
        })
    }
}

fn matchers(provider: &Value) -> Option<Vec<String>> {
    if provider.get("type")?.as_str()? != "inline" {
        return None;
    }
    let behavior = provider.get("behavior")?.as_str()?;
    let items = provider.get("payload")?.as_sequence()?;
    if items.is_empty() || items.len() >= MAX_NODES {
        return None;
    }
    let mut bytes = MAX_BYTES;
    items
        .iter()
        .map(|v| {
            let raw = v.as_str()?.trim();
            if raw.is_empty() || raw.len() > bytes || raw.contains(['\r', '\n']) {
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
