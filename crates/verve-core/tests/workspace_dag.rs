//! Verifies the Cargo workspace unidirectional dependency DAG, direct & transitive headless
//! UI-isolation boundaries, and vertical feature-slice import isolation.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const EXPECTED_INTERNAL_EDGES: &[(&str, &[&str])] = &[
    ("verve-protocol", &[]),
    ("verve-config", &[]),
    ("verve-kernel", &[]),
    ("verve-sys", &[]),
    ("verve-kernel-mihomo", &["verve-kernel"]),
    ("verve-compiler", &["verve-config", "verve-kernel"]),
    ("verve-sync", &["verve-config"]),
    (
        "verve-core",
        &[
            "verve-protocol",
            "verve-config",
            "verve-kernel",
            "verve-kernel-mihomo",
            "verve-compiler",
            "verve-sys",
            "verve-sync",
        ],
    ),
    ("verve-service", &["verve-protocol"]),
    ("verve-ui-kit", &[]),
    ("verve-editor", &["verve-ui-kit"]),
    ("verve-app", &["verve-core", "verve-ui-kit", "verve-editor"]),
];

const HEADLESS_CRATES: &[&str] = &[
    "verve-protocol",
    "verve-config",
    "verve-kernel",
    "verve-kernel-mihomo",
    "verve-compiler",
    "verve-sys",
    "verve-sync",
    "verve-core",
    "verve-service",
];

fn is_ui_dependency(name: &str) -> bool {
    matches!(name, "verve-ui-kit" | "verve-editor" | "verve-app" | "gpui")
        || name.starts_with("gpui-")
        || name.starts_with("gpui_")
}

#[test]
fn ui_packages_include_platform_and_component_crates() {
    for name in [
        "gpui",
        "gpui-base",
        "gpui-material-foundation",
        "gpui_renderer_d3d11",
        "verve-editor",
    ] {
        assert!(is_ui_dependency(name), "{name}");
    }
    for name in ["verve-core", "gpuimage", "other-gpui"] {
        assert!(!is_ui_dependency(name), "{name}");
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("verve-core must live under <workspace>/crates/verve-core")
        .to_path_buf()
}

fn load_workspace_metadata(no_deps: bool) -> Value {
    let manifest_path = workspace_root().join("Cargo.toml");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.args(["metadata", "--locked", "--all-features"]);
    if no_deps {
        cmd.arg("--no-deps");
    }
    cmd.args(["--format-version", "1", "--manifest-path"])
        .arg(&manifest_path);
    let output = cmd.output().expect("failed to execute `cargo metadata`");

    assert!(
        output.status.success(),
        "`cargo metadata` failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    serde_json::from_slice(&output.stdout).expect("invalid JSON from `cargo metadata`")
}

#[test]
fn workspace_dag_matches_architecture_and_is_headless_safe() {
    let metadata = load_workspace_metadata(true);
    let packages = metadata["packages"]
        .as_array()
        .expect("`metadata.packages` must be an array");

    let expected_map: BTreeMap<&str, BTreeSet<&str>> = EXPECTED_INTERNAL_EDGES
        .iter()
        .map(|(crate_name, deps)| (*crate_name, deps.iter().copied().collect()))
        .collect();

    let mut actual_internal: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut all_deps_by_crate: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for pkg in packages {
        let name = pkg["name"]
            .as_str()
            .expect("package name must be a string")
            .to_owned();
        let deps = pkg["dependencies"]
            .as_array()
            .expect("package dependencies must be an array");

        let mut all_deps = BTreeSet::new();
        let mut internal_deps = BTreeSet::new();
        for dep in deps {
            let dep_name = dep["name"]
                .as_str()
                .expect("dependency name must be a string")
                .to_owned();
            all_deps.insert(dep_name.clone());
            if expected_map.contains_key(dep_name.as_str()) {
                internal_deps.insert(dep_name);
            }
        }

        actual_internal.insert(name.clone(), internal_deps);
        all_deps_by_crate.insert(name, all_deps);
    }

    // 1. All 12 workspace crates exist (and no unexpected workspace members).
    let actual_names: BTreeSet<&str> = actual_internal.keys().map(String::as_str).collect();
    let expected_names: BTreeSet<&str> = expected_map.keys().copied().collect();
    assert_eq!(
        actual_names, expected_names,
        "workspace crate set must match the 12 crates in docs/architecture.zh.md §3"
    );

    // 2. Internal dependency edges match docs/architecture.zh.md §3 exactly.
    for (crate_name, expected_deps) in &expected_map {
        let actual_deps: BTreeSet<&str> = actual_internal[*crate_name]
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(
            &actual_deps, expected_deps,
            "internal dependencies for `{crate_name}` do not match architecture DAG"
        );
    }

    // Verify no reverse or cyclic edges via Kahn's topological sort.
    let mut in_degree: BTreeMap<&str, usize> =
        expected_names.iter().map(|&name| (name, 0)).collect();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (crate_name, deps) in &actual_internal {
        for dep in deps {
            *in_degree.get_mut(crate_name.as_str()).unwrap() += 1;
            dependents
                .entry(dep.as_str())
                .or_default()
                .push(crate_name.as_str());
        }
    }

    let mut queue: VecDeque<&str> = in_degree
        .iter()
        .filter_map(|(&name, &deg)| (deg == 0).then_some(name))
        .collect();
    let mut visited = 0usize;
    while let Some(node) = queue.pop_front() {
        visited += 1;
        if let Some(children) = dependents.get(node) {
            for &child in children {
                let deg = in_degree.get_mut(child).unwrap();
                *deg -= 1;
                if *deg == 0 {
                    queue.push_back(child);
                }
            }
        }
    }
    assert_eq!(
        visited,
        expected_names.len(),
        "workspace internal dependency graph must be acyclic"
    );

    // 3. Direct check: Headless crates must never depend on GPUI or UI crates.
    for headless in HEADLESS_CRATES {
        let deps = &all_deps_by_crate[*headless];
        if let Some(forbidden) = deps.iter().find(|name| is_ui_dependency(name)) {
            panic!("headless crate `{headless}` must not depend on `{forbidden}`");
        }
    }
}

#[test]
fn headless_crates_have_no_transitive_ui_dependencies() {
    let metadata = load_workspace_metadata(false);
    let packages = metadata["packages"]
        .as_array()
        .expect("`metadata.packages` must be an array");
    let resolve_nodes = metadata["resolve"]["nodes"]
        .as_array()
        .expect("`metadata.resolve.nodes` must be an array");

    let members = metadata["workspace_members"]
        .as_array()
        .expect("workspace member IDs");
    let mut id_to_name: BTreeMap<String, String> = BTreeMap::new();
    let mut name_to_id: BTreeMap<String, String> = BTreeMap::new();
    for pkg in packages {
        let id = pkg["id"].as_str().expect("pkg id").to_owned();
        let name = pkg["name"].as_str().expect("pkg name").to_owned();
        id_to_name.insert(id.clone(), name.clone());
        if HEADLESS_CRATES.contains(&name.as_str()) && members.contains(&pkg["id"]) {
            name_to_id.insert(name, id);
        }
    }

    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for node in resolve_nodes {
        let id = node["id"].as_str().expect("node id").to_owned();
        let deps = node["dependencies"]
            .as_array()
            .expect("node dependencies")
            .iter()
            .map(|v| v.as_str().expect("dependency ID").to_owned())
            .collect();
        adj.insert(id, deps);
    }

    for headless in HEADLESS_CRATES {
        let root_id = name_to_id
            .get(*headless)
            .unwrap_or_else(|| panic!("headless crate `{headless}` missing from resolve graph"));
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        queue.push_back(root_id.clone());
        visited.insert(root_id.clone());

        while let Some(curr) = queue.pop_front() {
            let name = &id_to_name[&curr];
            assert!(
                !is_ui_dependency(name),
                "headless crate `{headless}` transitively depends on UI crate `{name}`"
            );
            for child in &adj[&curr] {
                if visited.insert(child.clone()) {
                    queue.push_back(child.clone());
                }
            }
        }
    }
}

#[path = "workspace_dag/features.rs"]
mod features;
