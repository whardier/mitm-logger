//! The allow list check: direct dependencies of each crate are a subset of its entry in
//! `policy/allowed-deps.toml` (Requirement 2 criteria 3, 4, and 5 of the foundation spec).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cargo_metadata::{DependencyKind, Metadata};

use crate::allow::AllowList;
use crate::report::Violation;

/// Rule name printed with each violation.
const RULE: &str = "allow-list";

/// The direct dependencies of one Workspace crate, by package name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CrateDeps {
    pub name: String,
    /// Manifest that declares the dependencies, reported as the violating file.
    pub manifest: PathBuf,
    /// Normal and build dependencies.
    pub dependencies: BTreeSet<String>,
    /// Development dependencies.
    pub dev_dependencies: BTreeSet<String>,
}

/// Collects the direct dependencies of every Workspace member. Manifest paths are made relative
/// to `root` when possible.
// Wired into `run_checks` by `main.rs`.
pub fn crate_deps(metadata: &Metadata, root: &Path) -> Vec<CrateDeps> {
    metadata
        .workspace_packages()
        .into_iter()
        .map(|package| {
            let mut deps = CrateDeps {
                name: package.name.to_string(),
                manifest: relative_to(root, package.manifest_path.as_std_path()),
                ..CrateDeps::default()
            };
            for dependency in &package.dependencies {
                let target = match dependency.kind {
                    DependencyKind::Development => &mut deps.dev_dependencies,
                    _ => &mut deps.dependencies,
                };
                target.insert(dependency.name.clone());
            }
            deps
        })
        .collect()
}

fn relative_to(root: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(root).unwrap_or(path).to_path_buf()
}

/// Reports every direct dependency that the crate's allow list entry does not list. A crate
/// without an entry, or an entry without the matching key, may depend on nothing of that kind.
/// Normal and build dependencies are checked against `dependencies`, development dependencies
/// against `dev-dependencies`.
pub fn check_allow_list(manifests: &[CrateDeps], allow: &AllowList) -> Vec<Violation> {
    let mut violations = Vec::new();
    for manifest in manifests {
        let entry = allow.entries.get(&manifest.name);
        let listed = |kind: Kind| -> BTreeSet<&str> {
            entry
                .map(|entry| match kind {
                    Kind::Normal => &entry.dependencies,
                    Kind::Dev => &entry.dev_dependencies,
                })
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect()
        };
        for (kind, declared) in [
            (Kind::Normal, &manifest.dependencies),
            (Kind::Dev, &manifest.dev_dependencies),
        ] {
            let allowed = listed(kind);
            for dependency in declared {
                if !allowed.contains(dependency.as_str()) {
                    violations.push(Violation::new(
                        manifest.manifest.clone(),
                        RULE,
                        format!(
                            "{} declares {} dependency {} that is not in its entry in {}",
                            manifest.name,
                            kind.label(),
                            dependency,
                            crate::ALLOW_LIST_PATH,
                        ),
                    ));
                }
            }
        }
    }
    violations
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    Normal,
    Dev,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Normal => "a",
            Kind::Dev => "a development",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deps(name: &str, normal: &[&str], dev: &[&str]) -> CrateDeps {
        CrateDeps {
            name: name.to_string(),
            manifest: PathBuf::from(format!("crates/{name}/Cargo.toml")),
            dependencies: normal.iter().map(|d| d.to_string()).collect(),
            dev_dependencies: dev.iter().map(|d| d.to_string()).collect(),
        }
    }

    fn allow(text: &str) -> AllowList {
        AllowList::parse(text).expect("valid allow list")
    }

    #[test]
    fn listed_dependencies_pass() {
        let list = allow("[a]\ndependencies = [\"x\"]\ndev-dependencies = [\"y\"]\n");
        assert!(check_allow_list(&[deps("a", &["x"], &["y"])], &list).is_empty());
    }

    #[test]
    fn unlisted_dependency_is_reported_with_manifest_and_rule() {
        let list = allow("[a]\ndependencies = [\"x\"]\n");
        let found = check_allow_list(&[deps("a", &["x", "z"], &[])], &list);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].file, PathBuf::from("crates/a/Cargo.toml"));
        assert_eq!(found[0].rule, "allow-list");
        assert!(found[0].message.contains('z'));
    }

    #[test]
    fn crate_without_entry_may_depend_on_nothing() {
        let found = check_allow_list(&[deps("b", &["x"], &["y"])], &AllowList::default());
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn kinds_are_checked_separately() {
        let list = allow("[a]\ndependencies = [\"x\"]\ndev-dependencies = [\"y\"]\n");
        let found = check_allow_list(&[deps("a", &["y"], &["x"])], &list);
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn real_workspace_passes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .to_path_buf();
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(root.join("Cargo.toml"))
            .exec()
            .expect("metadata");
        let list = AllowList::load(&root.join(crate::ALLOW_LIST_PATH)).expect("allow list");
        let found = check_allow_list(&crate_deps(&metadata, &root), &list);
        assert!(found.is_empty(), "{found:?}");
    }
}
