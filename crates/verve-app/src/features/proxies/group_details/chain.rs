//! Follow the references reported by one topology snapshot, never a connection trace.

use std::collections::HashSet;

use crate::bridge::proxy_groups::is_builtin_proxy;
use verve_core::{ProxiesSlice, kernel::ProxyGroup};

const MAX_HOPS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Group,
    Node,
    Dialer,
    Builtin,
    Unselected,
    Missing,
    Cycle,
    Limit,
}

pub(super) fn trace<'a>(root: &'a ProxyGroup, proxies: &'a ProxiesSlice) -> Vec<(Kind, &'a str)> {
    let mut seen = HashSet::from([root.name.as_str()]);
    let mut next = root.now.as_deref();
    let mut dialer = false;
    let mut hops = Vec::new();
    while let Some(name) = next.map(str::trim).filter(|v| !v.is_empty()) {
        if !seen.insert(name) {
            hops.push((Kind::Cycle, name));
            break;
        }
        if hops.len() == MAX_HOPS {
            hops.push((Kind::Limit, name));
            break;
        }
        if is_builtin_proxy(name) {
            hops.push((Kind::Builtin, name));
            break;
        }
        if let Some(group) = proxies.groups.iter().find(|g| g.name == name) {
            next = group.now.as_deref();
            if next.is_none_or(|v| v.trim().is_empty()) {
                hops.push((Kind::Unselected, name));
                break;
            }
            hops.push((Kind::Group, name));
        } else if let Some(node) = proxies.nodes.get(name) {
            hops.push((if dialer { Kind::Dialer } else { Kind::Node }, name));
            dialer = true;
            next = node.dialer_proxy.as_deref();
        } else {
            hops.push((Kind::Missing, name));
            break;
        }
    }
    if hops.is_empty() {
        hops.push((Kind::Unselected, &root.name));
    }
    hops
}

#[cfg(test)]
mod tests {
    use super::*;
    use verve_core::kernel::ProxyGroupKind;

    fn group(name: &str, now: &str) -> ProxyGroup {
        ProxyGroup {
            name: name.into(),
            now: Some(now.into()),
            kind: ProxyGroupKind::Select,
            all: Vec::new(),
            hidden: false,
            fixed: None,
            test_url: None,
        }
    }

    #[test]
    fn nested_selection_reports_the_exact_stop() {
        let root = group("root", "child");
        let mut p = ProxiesSlice::default();
        for (name, expected) in [
            ("root", Kind::Cycle),
            ("lost", Kind::Missing),
            ("DIRECT", Kind::Builtin),
        ] {
            p.groups = vec![group("child", name)];
            assert_eq!(trace(&root, &p), [(Kind::Group, "child"), (expected, name)]);
        }
        p.groups = vec![group("child", " ")];
        assert_eq!(trace(&root, &p), [(Kind::Unselected, "child")]);
    }

    #[test]
    fn long_chains_stop_before_expanding_the_next_group() {
        let mut p = ProxiesSlice::default();
        p.groups
            .extend((0..40).map(|i| group(&i.to_string(), &(i + 1).to_string())));
        assert_eq!(
            trace(&group("root", "0"), &p).last(),
            Some(&(Kind::Limit, "32"))
        );
    }
}
