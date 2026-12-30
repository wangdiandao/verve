//! Bounded structural implication. Never expand logical expressions into normal-form products.
use super::{
    CompiledRules,
    inline::{MAX_BYTES, MAX_NODES},
};
use ipnet::IpNet;

#[derive(Clone, Copy)]
struct Budget<'a> {
    in_provider: bool,
    nodes: usize,
    bytes: usize,
    sets: Option<&'a CompiledRules>,
}

pub(super) struct Condition<'a> {
    pub(super) policy: &'a str,
    expression: Expr<'a>,
}

enum Expr<'a> {
    Leaf(Atom<'a>, bool),
    All(Vec<Self>),
    Any(Vec<Self>),
}

struct Atom<'a> {
    kind: &'a str,
    payload: &'a str,
    no_resolve: bool,
    network: Option<IpNet>,
}

impl<'a> Condition<'a> {
    pub(super) fn parse(rule: &'a str) -> Option<Self> {
        Self::parse_with_sets(rule, None)
    }

    pub(super) fn parse_with_sets(rule: &'a str, sets: Option<&'a CompiledRules>) -> Option<Self> {
        if rule.len() > MAX_BYTES {
            return None;
        }
        let (mut matcher, mut policy) = rule.rsplit_once(',')?;
        let no_resolve = policy.trim().eq_ignore_ascii_case("no-resolve");
        if no_resolve {
            (matcher, policy) = matcher.rsplit_once(',')?;
        }
        let policy = policy.trim();
        if policy.is_empty() {
            return None;
        }
        let mut budget = Budget {
            in_provider: false,
            nodes: MAX_NODES,
            bytes: MAX_BYTES - rule.len(),
            sets,
        };
        let expression = Expr::parse(matcher, false, no_resolve, 1, &mut budget)?;
        Some(Self { policy, expression })
    }

    /// Compare a single predicate to a flat provider in linear time. Each member
    /// has its own expression budget, and members cannot reference other sets.
    pub(super) fn comparison(
        &self,
        rule: &'a str,
        sets: Option<&'a CompiledRules>,
    ) -> Option<Self> {
        let mut other = Self::parse_with_sets(rule, sets)?;
        if matches!(&self.expression, Expr::Leaf(candidate, false) if candidate.kind!="RULE-SET")
            && let Expr::Leaf(atom, false) = &other.expression
            && atom.kind == "RULE-SET"
            && let Some(items) = sets.and_then(|s| s.providers.get(atom.payload))
        {
            let members = items
                .iter()
                .map(|item| {
                    let mut budget = Budget {
                        bytes: MAX_BYTES,
                        nodes: MAX_NODES,
                        in_provider: true,
                        sets: None,
                    };
                    Expr::parse(item, false, atom.no_resolve, 1, &mut budget)
                })
                .collect::<Option<Vec<_>>>();
            if let Some(members) = members {
                other.expression = Expr::Any(members);
            }
        }
        Some(other)
    }

    pub(super) fn covers(&self, other: &Self) -> bool {
        self.expression.covers(&other.expression)
    }

    pub(super) fn overlaps_branches(&self, other: &Self) -> bool {
        self.expression.splits(&other.expression) || other.expression.splits(&self.expression)
    }
}

impl<'a> Expr<'a> {
    fn parse(
        input: &'a str,
        negated: bool,
        no_resolve: bool,
        depth: usize,
        budget: &mut Budget<'a>,
    ) -> Option<Self> {
        if depth > 12 || budget.nodes == 0 {
            return None;
        }
        budget.nodes -= 1;
        let (kind, payload) = input.trim().split_once(',')?;
        let (kind, payload) = (kind.trim(), payload.trim());
        if !matches!(kind, "AND" | "OR" | "NOT") {
            if budget.in_provider && kind == "RULE-SET" {
                return None;
            }
            let atom = Atom::parse(kind, payload, no_resolve)?;
            if kind == "RULE-SET"
                && let Some(items) = budget.sets.and_then(|s| s.providers.get(atom.payload))
                && let Some(expanded) = Self::expand(items, negated, atom.no_resolve, depth, budget)
            {
                return Some(expanded);
            }
            return Some(Self::Leaf(atom, negated));
        }
        if no_resolve {
            return None;
        }
        let mut rest = payload.strip_prefix('(')?.strip_suffix(')')?.trim();
        let mut terms = Vec::new();
        loop {
            let inner = rest.strip_prefix('(')?;
            let mut level = 0;
            let end = inner.bytes().position(|byte| {
                match byte {
                    b'(' => level += 1,
                    b')' if level == 0 => return true,
                    b')' => level -= 1,
                    _ => {}
                }
                false
            })?;
            terms.push(Self::parse(
                &inner[..end],
                negated ^ (kind == "NOT"),
                false,
                depth + 1,
                budget,
            )?);
            rest = inner[end + 1..].trim();
            if rest.is_empty() {
                break;
            }
            rest = rest.strip_prefix(',')?.trim_start();
        }
        if kind == "NOT" {
            return (terms.len() == 1).then(|| terms.remove(0));
        }
        if terms.len() < 2 {
            return None;
        }
        // Push negation to leaves by exchanging union and intersection.
        Some(if (kind == "AND") ^ negated {
            Self::All(terms)
        } else {
            Self::Any(terms)
        })
    }

    fn expand(
        items: &'a [String],
        negated: bool,
        no_resolve: bool,
        depth: usize,
        budget: &mut Budget<'a>,
    ) -> Option<Self> {
        // Charge failed attempts too. Keep an opaque reference if any member is unsupported.
        if items.len() > budget.nodes {
            return None;
        }
        let mut members = Vec::with_capacity(items.len());
        for item in items {
            budget.bytes = budget.bytes.checked_sub(item.len())?;
            let mut inner = Budget {
                in_provider: true,
                ..*budget
            };
            let member = Self::parse(item, negated, no_resolve, depth + 1, &mut inner);
            budget.nodes = inner.nodes;
            members.push(member?);
        }
        Some(if negated {
            Self::All(members)
        } else {
            Self::Any(members)
        })
    }

    fn covers(&self, other: &Self) -> bool {
        match (self, other) {
            (_, Self::Any(parts)) => parts.iter().all(|p| self.covers(p)),
            (Self::All(parts), _) => parts.iter().all(|p| p.covers(other)),
            // An intersection may contain the whole union as one of its requirements.
            (Self::Any(_), Self::All(parts))
                if parts
                    .iter()
                    .any(|p| matches!(p, Self::Any(_)) && self.covers(p)) =>
            {
                true
            }
            (Self::Any(parts), _) => parts.iter().any(|p| p.covers(other)),
            (_, Self::All(parts)) => parts.iter().any(|p| self.covers(p)),
            (Self::Leaf(a, false), Self::Leaf(b, false)) => a.covers(b),
            (Self::Leaf(a, true), Self::Leaf(b, true)) => b.covers(a),
            (Self::Leaf(a, true), Self::Leaf(b, false)) => a.disjoint(b),
            _ => false,
        }
    }

    fn splits(&self, other: &Self) -> bool {
        let Self::Any(parts) = other else {
            return false;
        };
        parts.iter().any(|p| self.covers(p)) && parts.iter().any(|p| self.disjoint(p))
    }

    fn disjoint(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Any(parts), _) => parts.iter().all(|p| p.disjoint(other)),
            (Self::All(parts), _) => parts.iter().any(|p| p.disjoint(other)),
            (_, Self::Any(_) | Self::All(_)) => other.disjoint(self),
            (Self::Leaf(a, false), Self::Leaf(b, false)) => a.disjoint(b),
            (Self::Leaf(a, false), Self::Leaf(b, true)) => b.covers(a),
            (Self::Leaf(a, true), Self::Leaf(b, false)) => a.covers(b),
            _ => false,
        }
    }
}

impl<'a> Atom<'a> {
    fn parse(kind: &'a str, raw: &'a str, outer_no_resolve: bool) -> Option<Self> {
        let (payload, no_resolve) = match raw.split_once(',') {
            Some((value, flag))
                if !outer_no_resolve && flag.trim().eq_ignore_ascii_case("no-resolve") =>
            {
                (value.trim(), true)
            }
            Some(_) if kind != "PROCESS-PATH" => return None,
            _ => (raw, outer_no_resolve),
        };
        if payload.is_empty() || payload.contains(['(', ')']) {
            return None;
        }
        let network = match kind {
            "IP-CIDR" | "IP-CIDR6" | "SRC-IP-CIDR" => Some(payload.parse().ok()?),
            "DOMAIN" | "DOMAIN-SUFFIX" | "DOMAIN-KEYWORD"
                if payload.is_ascii()
                    && !payload.contains(['*', '+'])
                    && !payload.starts_with('.') =>
            {
                None
            }
            "PROCESS-NAME" | "PROCESS-PATH" | "GEOIP" | "GEOSITE" | "NETWORK" | "DST-PORT"
            | "SRC-PORT" | "IN-TYPE" | "RULE-SET" => None,
            _ => return None,
        };
        Some(Self {
            kind,
            payload,
            no_resolve,
            network,
        })
    }

    fn disjoint(&self, other: &Self) -> bool {
        if self.no_resolve != other.no_resolve {
            return false;
        }
        let domain = |k: &str| matches!(k, "DOMAIN" | "DOMAIN-SUFFIX");
        if domain(self.kind) && domain(other.kind) {
            return !self.covers(other) && !other.covers(self);
        }
        if let (Some(a), Some(b)) = (self.network, other.network) {
            return self.kind == other.kind && !a.contains(&b) && !b.contains(&a);
        }
        self.kind == "NETWORK"
            && other.kind == "NETWORK"
            && matches!(
                (self.payload, other.payload),
                ("TCP", "UDP") | ("UDP", "TCP")
            )
    }

    fn covers(&self, other: &Self) -> bool {
        if self.no_resolve != other.no_resolve {
            return false;
        }
        if let (Some(a), Some(b)) = (self.network, other.network) {
            return (self.kind == "SRC-IP-CIDR") == (other.kind == "SRC-IP-CIDR") && a.contains(&b);
        }
        let (a, b) = (self.payload, other.payload);
        match (self.kind, other.kind) {
            ("DOMAIN-SUFFIX", "DOMAIN" | "DOMAIN-SUFFIX") => {
                b.eq_ignore_ascii_case(a)
                    || (b.len() > a.len()
                        && b.as_bytes()[b.len() - a.len() - 1] == b'.'
                        && b[b.len() - a.len()..].eq_ignore_ascii_case(a))
            }
            ("DOMAIN-KEYWORD", "DOMAIN" | "DOMAIN-SUFFIX" | "DOMAIN-KEYWORD") => {
                b.to_ascii_lowercase().contains(&a.to_ascii_lowercase())
            }
            ("DOMAIN", "DOMAIN") => a.eq_ignore_ascii_case(b),
            _ => self.kind == other.kind && a == b,
        }
    }
}
