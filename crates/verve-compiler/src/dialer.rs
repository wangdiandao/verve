//! Static proxy chains have at most one outgoing dialer per node.

use std::collections::HashMap;

/// Return the first loop in declaration order, excluding any prefix leading into it.
/// Iterative traversal keeps long subscription chains off the call stack.
pub(crate) fn find_cycle(edges: &[(String, String)]) -> Option<Vec<&str>> {
    let targets: HashMap<_, _> = edges
        .iter()
        .map(|(name, target)| (name.as_str(), target.as_str()))
        .collect();
    // Each traversal appends a contiguous range. Earlier ranges are already resolved.
    let mut path = Vec::new();
    let mut positions = HashMap::new();
    for (start, _) in edges {
        let first = path.len();
        let mut current = start.as_str();
        while let Some(&next) = targets.get(current) {
            if let Some(&index) = positions.get(current) {
                if index >= first {
                    return Some(path.split_off(index));
                }
                break;
            }
            positions.insert(current, path.len());
            path.push(current);
            current = next;
        }
    }
    None
}

#[test]
fn long_chains_and_shared_tails_are_iterative() {
    let mut edges: Vec<_> = (0..10000)
        .map(|i| (i.to_string(), (i + 1).to_string()))
        .collect();
    edges.push(("shared".into(), "1".into()));
    assert_eq!(find_cycle(&edges), None);
    edges.push(("10000".into(), "9999".into()));
    assert_eq!(find_cycle(&edges), Some(vec!["9999", "10000"]));
}
