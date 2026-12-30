//! Immutable intervals for comparing whole providers without expanding a logical product.
use super::{CompiledRules, Relation};
use ipnet::IpNet;
use std::borrow::Cow;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Domain(Vec<u8>),
    V4(u32),
    V6(u128),
}

impl Key {
    fn touches(&self, next: &Self) -> bool {
        self >= next
            || match (self, next) {
                (Self::V4(a), Self::V4(b)) => a.checked_add(1) == Some(*b),
                (Self::V6(a), Self::V6(b)) => a.checked_add(1) == Some(*b),
                _ => false,
            }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Index(Vec<(Key, Key)>);

fn interval(text: &str) -> Option<(Key, Key)> {
    let (kind, value) = text.split_once(',')?;
    if value.contains([',', '*', '+', '(', ')']) || value.is_empty() {
        return None;
    }
    match kind {
        "IP-CIDR" | "IP-CIDR6" => match value.parse::<IpNet>().ok()? {
            IpNet::V4(n) => Some((Key::V4(n.network().into()), Key::V4(n.broadcast().into()))),
            IpNet::V6(n) => Some((Key::V6(n.network().into()), Key::V6(n.broadcast().into()))),
        },
        "DOMAIN" | "DOMAIN-SUFFIX" => {
            // Terminating every reversed label keeps example.org distinct from notexample.org.
            let children = kind == "DOMAIN" && value.starts_with('.');
            let name = if children { &value[1..] } else { value };
            let mut key = Vec::new();
            for label in name.rsplit('.') {
                if label.is_empty()
                    || !label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                {
                    return None;
                }
                key.extend(label.bytes().map(|b| b.to_ascii_lowercase()));
                key.push(0);
            }
            let mut end = key.clone();
            if children || kind == "DOMAIN-SUFFIX" {
                end.push(255);
            }
            if children {
                key.push(0);
            }
            Some((Key::Domain(key), Key::Domain(end)))
        }
        _ => None,
    }
}

impl Index {
    pub(super) fn build(entries: &[String]) -> Option<Self> {
        let mut spans = entries
            .iter()
            .map(|s| interval(s))
            .collect::<Option<Vec<_>>>()?;
        spans.sort_unstable();
        let mut merged: Vec<(Key, Key)> = Vec::new();
        for (start, end) in spans {
            if let Some((_, last)) = merged.last_mut()
                && last.touches(&start)
            {
                if end > *last {
                    *last = end;
                }
            } else {
                merged.push((start, end));
            }
        }
        (!merged.is_empty()).then_some(Self(merged))
    }

    fn covers(&self, other: &Self) -> bool {
        other.0.iter().all(|(a, b)| {
            let idx = self.0.partition_point(|(_, end)| end < a);
            self.0
                .get(idx)
                .is_some_and(|(start, end)| start <= a && b <= end)
        })
    }

    fn intersects(&self, other: &Self) -> bool {
        let (small, big) = if self.0.len() < other.0.len() {
            (self, other)
        } else {
            (other, self)
        };
        small.0.iter().any(|(a, b)| {
            let idx = big.0.partition_point(|(_, end)| end < a);
            big.0.get(idx).is_some_and(|(start, _)| start <= b)
        })
    }
}

struct Operand<'a> {
    set: Cow<'a, Index>,
    policy: &'a str,
    flag: bool,
}
fn parse<'a>(compiled: &'a CompiledRules, line: &'a str) -> Option<Operand<'a>> {
    let (body, flag) = line
        .strip_suffix(",no-resolve")
        .map_or((line, false), |s| (s, true));
    let (matcher, policy) = body.rsplit_once(',')?;
    let set = if let Some(name) = matcher.strip_prefix("RULE-SET,") {
        Cow::Borrowed(compiled.indexes.get(name)?.as_ref())
    } else {
        Cow::Owned(Index(vec![interval(matcher)?]))
    };
    Some(Operand { set, policy, flag })
}

/// None falls through to the bounded logical comparator. Some(None) proves disjointness.
pub(super) fn compare(
    compiled: &CompiledRules,
    left: &str,
    right: &str,
    before: bool,
) -> Option<Option<Relation>> {
    if !left.starts_with("RULE-SET,") && !right.starts_with("RULE-SET,") {
        return None;
    }
    let a = parse(compiled, left)?;
    let b = parse(compiled, right)?;
    if a.flag != b.flag || !a.set.intersects(&b.set) {
        return Some(None);
    }
    let wider = a.set.covers(&b.set);
    let narrower = b.set.covers(&a.set);
    Some(Some(if wider && narrower {
        if a.policy == b.policy {
            Relation::Duplicate
        } else {
            Relation::Conflict
        }
    } else if before && narrower {
        Relation::Blocked
    } else if before && wider {
        Relation::Exception
    } else if wider {
        Relation::Shadows
    } else {
        Relation::Partial
    }))
}
