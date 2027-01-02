//! Checks direct Rust references between feature slices, including imports in inline modules.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use syn::ext::IdentExt;
use syn::visit::{self, Visit};
use syn::{ItemMod, ItemUse, UseTree};

const SLICES: &[&str] = &["overview", "proxies", "profiles", "activity", "settings"];

struct References {
    // Number of super segments needed to reach the features module.
    depth: usize,
    targets: BTreeSet<String>,
}

impl References {
    fn check(&mut self, path: &[String], import: bool) {
        let parents = path.iter().take_while(|s| *s == "super").count();
        let (mut suffix, at_root) = match path {
            [root, rest @ ..] if root == "crate" => (rest, true),
            _ if parents == self.depth + 1 => (&path[parents..], true),
            _ if parents == self.depth => (&path[parents..], false),
            _ => return,
        };
        if at_root {
            match suffix.first().map(String::as_str) {
                Some("features") => suffix = &suffix[1..],
                None | Some("self" | "*") if import => (),
                _ => return,
            }
        }
        match suffix.first().map(String::as_str) {
            Some(name) if SLICES.contains(&name) => {
                self.targets.insert(name.to_owned());
            }
            None | Some("self" | "*") if import => {
                self.targets.insert("features namespace".to_owned());
            }
            _ => {}
        }
    }

    fn import(&mut self, tree: &UseTree, path: &mut Vec<String>) {
        match tree {
            UseTree::Group(group) => {
                for item in &group.items {
                    self.import(item, path);
                }
                return;
            }
            UseTree::Path(node) => {
                path.push(node.ident.unraw().to_string());
                self.import(&node.tree, path);
                path.pop();
                return;
            }
            UseTree::Name(node) => path.push(node.ident.unraw().to_string()),
            UseTree::Rename(node) => path.push(node.ident.unraw().to_string()),
            UseTree::Glob(_) => path.push("*".into()),
        }
        self.check(path, true);
        path.pop();
    }
}

impl<'ast> Visit<'ast> for References {
    fn visit_item_use(&mut self, item: &'ast ItemUse) {
        self.import(&item.tree, &mut Vec::new());
    }

    fn visit_item_mod(&mut self, item: &'ast ItemMod) {
        self.depth += 1;
        visit::visit_item_mod(self, item);
        self.depth -= 1;
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        let segments: Vec<_> = path
            .segments
            .iter()
            .map(|s| s.ident.unraw().to_string())
            .collect();
        self.check(&segments, false);
        visit::visit_path(self, path);
    }
}

fn violations(source: &str, owner: &str, depth: usize) -> syn::Result<BTreeSet<String>> {
    let mut references = References {
        depth,
        targets: BTreeSet::new(),
    };
    references.visit_file(&syn::parse_file(source)?);
    references.targets.remove(owner);
    Ok(references.targets)
}

fn check_tree(root: &Path, dir: &Path, failures: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|err| panic!("{}: {err}", dir.display())) {
        let entry = entry.expect("read feature directory entry");
        let file = entry.path();
        let kind = entry.file_type().expect("read feature file type");
        assert!(!kind.is_symlink(), "unexpected symlink {}", file.display());
        if kind.is_dir() {
            if dir == root {
                let name = entry.file_name();
                assert!(
                    SLICES.contains(&name.to_str().expect("UTF-8 slice name")),
                    "register {} in SLICES",
                    file.display()
                );
            }
            check_tree(root, &file, failures);
        } else if file.extension().is_some_and(|ext| ext == "rs") {
            let rel = file.strip_prefix(root).unwrap();
            let owner = rel
                .iter()
                .next()
                .unwrap()
                .to_str()
                .expect("UTF-8 module name");
            let depth = rel.iter().count() - usize::from(file.ends_with("mod.rs"));
            let source =
                fs::read_to_string(&file).unwrap_or_else(|err| panic!("{}: {err}", rel.display()));
            for target in violations(&source, owner, depth)
                .unwrap_or_else(|err| panic!("{}: {err}", rel.display()))
            {
                failures.push(format!("{} references {target}", rel.display()));
            }
        }
    }
}

#[test]
fn slices_are_independent() {
    let root = super::workspace_root().join("crates/verve-app/src/features");
    for slice in SLICES {
        let module = root.join(slice).join("mod.rs");
        assert!(module.is_file(), "missing {}", module.display());
    }
    let mut failures = Vec::new();
    check_tree(&root, &root, &mut failures);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn detects_grouped_relative_and_qualified_paths() {
    let source = r#"
        use crate::{features::{
            r#settings::{self as settings_alias, Foo}, profiles as sub,
        }};
        mod inner { pub use super::super::proxies::*; }
        type Test = Option<crate::features::overview::Item>;
        use super::super::features::activity::Local;
    "#;
    let found = violations(source, "activity", 1).unwrap();
    assert_eq!(
        found,
        BTreeSet::from_iter(["overview", "profiles", "proxies", "settings"].map(String::from))
    );
}

#[test]
fn namespace_imports_cannot_hide_siblings() {
    for source in [
        "use crate as app;",
        "use crate::*;",
        "use crate::features as f;",
        "use super::*;",
        "use crate::features::{self, profile_metrics};",
    ] {
        assert!(
            !violations(source, "settings", 1).unwrap().is_empty(),
            "{source}"
        );
    }
}

#[test]
fn permits_local_paths_and_shared_helpers() {
    let source = r#"
        use crate::features::{activity::Item, profile_metrics::*};
        use super::service_check;
        mod tests { use super::*; }
        // use crate::features::overview;
        const TEXT: &str = "crate::features::proxies";
    "#;
    assert!(violations(source, "activity", 1).unwrap().is_empty());
}
