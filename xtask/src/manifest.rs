//! Manifest checks (Requirement 1 criteria 1, 2, 3, 12, 13, and 14).
//!
//! Reads each member `Cargo.toml` next to the `cargo metadata` output, because metadata hides
//! whether a field was inherited from the root.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use cargo_metadata::Package;
use toml::Table;

use crate::Context;
use crate::graph;
use crate::report::Violation;

/// Binary and library crates that Requirement 1 criterion 1 and the design require.
pub const EXPECTED_CRATES: &[&str] = &[
    "mitm-logger",
    "mitm-ports",
    "mitm-record",
    "mitm-testkit",
    "mitm-http1",
    "mitm-http2",
    "mitm-ws",
    "mitm-sse",
    "mitm-capture",
    "mitm-spool",
    "mitm-policy",
    "mitm-ca",
    "mitm-fs",
    "mitm-clock",
    "mitm-intercept",
    "xtask",
];

/// Wire_Crates, which must forbid unsafe code.
pub const WIRE_CRATES: &[&str] = &["mitm-http1", "mitm-http2", "mitm-ws", "mitm-sse"];

/// Names of Rust standard library crates that no member may use.
pub const STD_CRATE_NAMES: &[&str] = &["core", "alloc", "std", "test", "proc_macro"];

const INHERITED_PACKAGE_FIELDS: &[&str] = &["edition", "rust-version", "publish"];
const DEPENDENCY_TABLES: &[&str] = &["dependencies", "dev-dependencies", "build-dependencies"];
const FORBID_UNSAFE: &str = "#![forbid(unsafe_code)]";

fn relative(root: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(root).unwrap_or(path).to_path_buf()
}

fn read_table(root: &Path, path: &Path) -> Result<Table, Violation> {
    let file = relative(root, path);
    let text = std::fs::read_to_string(path).map_err(|error| {
        Violation::new(&file, "manifest-readable", format!("cannot read: {error}"))
    })?;
    text.parse::<Table>().map_err(|error| {
        Violation::new(&file, "manifest-readable", format!("cannot parse: {error}"))
    })
}

/// True when `value` is `{ workspace = true }`.
fn inherits(value: &toml::Value) -> bool {
    value
        .as_table()
        .and_then(|table| table.get("workspace"))
        .and_then(toml::Value::as_bool)
        == Some(true)
}

/// Checks the root manifest: the shared package table and `publish = false`.
pub fn check_root(file: &Path, root: &Table) -> Vec<Violation> {
    let mut violations = Vec::new();
    let package = root
        .get("workspace")
        .and_then(|workspace| workspace.get("package"));
    for field in INHERITED_PACKAGE_FIELDS {
        if package.and_then(|package| package.get(*field)).is_none() {
            violations.push(Violation::new(
                file,
                "workspace-package",
                format!("[workspace.package] does not declare {field}"),
            ));
        }
    }
    let publish = package.and_then(|package| package.get("publish"));
    if publish.is_some() && publish.and_then(toml::Value::as_bool) != Some(false) {
        violations.push(Violation::new(
            file,
            "workspace-package",
            "[workspace.package] publish must be false",
        ));
    }
    violations
}

/// Checks that one member inherits package fields and dependency versions from the root.
pub fn check_inheritance(file: &Path, crate_name: &str, manifest: &Table) -> Vec<Violation> {
    let mut violations = Vec::new();
    let package = manifest.get("package");
    for field in INHERITED_PACKAGE_FIELDS {
        let inherited = package
            .and_then(|package| package.get(*field))
            .is_some_and(inherits);
        if !inherited {
            violations.push(Violation::new(
                file,
                "inherit-package",
                format!("{crate_name} must inherit {field} with `{field}.workspace = true`"),
            ));
        }
    }
    for table_name in DEPENDENCY_TABLES {
        let Some(table) = manifest.get(*table_name).and_then(toml::Value::as_table) else {
            continue;
        };
        for (dependency, value) in table {
            if !inherits(value) {
                violations.push(Violation::new(
                    file,
                    "inherit-dependency",
                    format!(
                        "{crate_name} [{table_name}] {dependency} must inherit with `{dependency}.workspace = true`"
                    ),
                ));
            }
        }
    }
    violations
}

/// True when the source text has `#![forbid(unsafe_code)]` outside a `//` comment line.
pub fn forbids_unsafe(source: &str) -> bool {
    source.lines().any(|line| {
        let squeezed: String = line.split_whitespace().collect();
        squeezed.starts_with(FORBID_UNSAFE)
    })
}

/// Reports each expected crate that is not a workspace member.
pub fn check_expected_crates(member_names: &BTreeSet<String>) -> Vec<Violation> {
    EXPECTED_CRATES
        .iter()
        .filter(|expected| !member_names.contains(**expected))
        .map(|expected| {
            Violation::new(
                "Cargo.toml",
                "expected-crate",
                format!("workspace has no member crate named {expected}"),
            )
        })
        .collect()
}

/// Reports a member whose name is a standard library crate or a third-party package.
pub fn check_crate_name(file: &Path, name: &str, third_party: &BTreeSet<String>) -> Vec<Violation> {
    if STD_CRATE_NAMES.contains(&name) || third_party.contains(name) {
        vec![Violation::new(
            file,
            "crate-name",
            format!("member crate {name} has the name of a third-party or standard library crate"),
        )]
    } else {
        Vec::new()
    }
}

/// Reports each workspace dependency of `name` that is declared without a `path`.
/// `declared` holds each dependency's name and whether it has a path.
pub fn check_path_dependencies(
    file: &Path,
    name: &str,
    declared: &[(&str, bool)],
    members: &BTreeSet<String>,
) -> Vec<Violation> {
    declared
        .iter()
        .filter(|(dependency, has_path)| members.contains(*dependency) && !has_path)
        .map(|(dependency, _)| {
            Violation::new(
                file,
                "path-dependency",
                format!("{name} depends on workspace crate {dependency} without a path"),
            )
        })
        .collect()
}

fn check_member(
    context: &Context,
    package: &Package,
    members: &BTreeSet<String>,
) -> Vec<Violation> {
    let root = &context.root;
    let name = package.name.as_str();
    let manifest_path = package.manifest_path.as_std_path();
    let file = relative(root, manifest_path);
    let mut violations = Vec::new();

    match read_table(root, manifest_path) {
        Ok(manifest) => violations.extend(check_inheritance(&file, name, &manifest)),
        Err(violation) => violations.push(violation),
    }

    let declared: Vec<(&str, bool)> = package
        .dependencies
        .iter()
        .map(|dependency| (dependency.name.as_str(), dependency.path.is_some()))
        .collect();
    violations.extend(check_path_dependencies(&file, name, &declared, members));

    if WIRE_CRATES.contains(&name) {
        let lib = package
            .targets
            .iter()
            .find(|target| target.kind.iter().any(|kind| kind.to_string() == "lib"));
        match lib {
            Some(target) => match std::fs::read_to_string(target.src_path.as_std_path()) {
                Ok(source) if forbids_unsafe(&source) => {}
                Ok(_) => violations.push(Violation::new(
                    relative(root, target.src_path.as_std_path()),
                    "forbid-unsafe",
                    format!("wire crate {name} must contain {FORBID_UNSAFE}"),
                )),
                Err(error) => violations.push(Violation::new(
                    relative(root, target.src_path.as_std_path()),
                    "forbid-unsafe",
                    format!("cannot read source of {name}: {error}"),
                )),
            },
            None => violations.push(Violation::new(
                &file,
                "forbid-unsafe",
                format!("wire crate {name} has no library target"),
            )),
        }
    }

    violations
}

/// Runs the manifest and graph checks against the workspace.
pub fn check_workspace(context: &Context) -> Vec<Violation> {
    let metadata = &context.metadata;
    let root_manifest = context.root.join("Cargo.toml");
    let members: Vec<&Package> = metadata.workspace_packages();
    let member_names: BTreeSet<String> = members
        .iter()
        .map(|package| package.name.to_string())
        .collect();
    let mut violations = Vec::new();

    violations.extend(check_expected_crates(&member_names));

    match read_table(&context.root, &root_manifest) {
        Ok(root) => violations.extend(check_root(Path::new("Cargo.toml"), &root)),
        Err(violation) => violations.push(violation),
    }

    let third_party: BTreeSet<String> = metadata
        .packages
        .iter()
        .filter(|package| !metadata.workspace_members.contains(&package.id))
        .map(|package| package.name.to_string())
        .collect();
    for package in &members {
        let name = package.name.as_str();
        violations.extend(check_crate_name(
            &relative(&context.root, package.manifest_path.as_std_path()),
            name,
            &third_party,
        ));
        violations.extend(check_member(context, package, &member_names));
    }

    let dependency_graph = graph::from_metadata(metadata);
    let dev_only = graph::dev_only_from_metadata(metadata);
    violations.extend(graph::check_graph(&dependency_graph, &dev_only, |name| {
        members
            .iter()
            .find(|package| package.name.as_str() == name)
            .map_or_else(
                || PathBuf::from("Cargo.toml"),
                |package| relative(&context.root, package.manifest_path.as_std_path()),
            )
    }));

    violations
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Table {
        text.parse().expect("test manifest parses")
    }

    #[test]
    fn inheriting_manifest_passes() {
        let manifest = parse(
            "[package]\nname = \"a\"\nedition.workspace = true\nrust-version.workspace = true\npublish.workspace = true\n[dependencies]\nbytes.workspace = true\n",
        );
        assert!(check_inheritance(Path::new("a/Cargo.toml"), "a", &manifest).is_empty());
    }

    #[test]
    fn local_edition_and_pinned_dependency_are_reported() {
        let manifest = parse(
            "[package]\nname = \"a\"\nedition = \"2021\"\nrust-version.workspace = true\npublish.workspace = true\n[dev-dependencies]\nbytes = \"1\"\n",
        );
        let rules: Vec<_> = check_inheritance(Path::new("a/Cargo.toml"), "a", &manifest)
            .into_iter()
            .map(|violation| violation.rule)
            .collect();
        assert_eq!(rules, ["inherit-package", "inherit-dependency"]);
    }

    #[test]
    fn root_must_declare_publish_false() {
        let ok = parse(
            "[workspace.package]\nedition = \"2024\"\nrust-version = \"1.85\"\npublish = false\n",
        );
        assert!(check_root(Path::new("Cargo.toml"), &ok).is_empty());
        let bad = parse(
            "[workspace.package]\nedition = \"2024\"\nrust-version = \"1.85\"\npublish = true\n",
        );
        assert_eq!(check_root(Path::new("Cargo.toml"), &bad).len(), 1);
    }

    #[test]
    fn forbid_unsafe_is_detected_outside_comments() {
        assert!(forbids_unsafe("//! docs\n#![forbid(unsafe_code)]\n"));
        assert!(!forbids_unsafe("// #![forbid(unsafe_code)]\n"));
        assert!(!forbids_unsafe("#![deny(unsafe_code)]\n"));
    }

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn expected_crates_pass_and_a_missing_one_is_reported() {
        assert!(check_expected_crates(&names(EXPECTED_CRATES)).is_empty());
        let without: Vec<&str> = EXPECTED_CRATES
            .iter()
            .copied()
            .filter(|name| *name != "mitm-ca")
            .collect();
        let found = check_expected_crates(&names(&without));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule, "expected-crate");
        assert!(found[0].message.contains("mitm-ca"));
    }

    #[test]
    fn crate_names_pass_and_clashes_are_reported() {
        let third = names(&["serde"]);
        let file = Path::new("crates/a/Cargo.toml");
        assert!(check_crate_name(file, "mitm-a", &third).is_empty());
        for clash in ["serde", "core", "alloc", "std", "test", "proc_macro"] {
            let found = check_crate_name(file, clash, &third);
            assert_eq!(found.len(), 1, "{clash}");
            assert_eq!(found[0].rule, "crate-name");
        }
    }

    #[test]
    fn path_dependencies_pass_and_a_versioned_internal_dependency_is_reported() {
        let members = names(&["mitm-a", "mitm-b"]);
        let file = Path::new("crates/mitm-a/Cargo.toml");
        let ok = [("mitm-b", true), ("serde", false)];
        assert!(check_path_dependencies(file, "mitm-a", &ok, &members).is_empty());
        let bad = [("mitm-b", false), ("serde", false)];
        let found = check_path_dependencies(file, "mitm-a", &bad, &members);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule, "path-dependency");
        assert!(found[0].message.contains("mitm-b"));
    }

    #[test]
    fn source_without_forbid_unsafe_is_rejected() {
        assert!(!forbids_unsafe("pub fn f() {}\n"));
    }

    #[test]
    fn real_workspace_passes_manifest_and_graph_checks() {
        let context = crate::load_context().expect("context");
        let found = check_workspace(&context);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn root_without_shared_fields_is_reported() {
        let bad = parse("[workspace.package]\nedition = \"2024\"\n");
        let rules: Vec<_> = check_root(Path::new("Cargo.toml"), &bad)
            .into_iter()
            .map(|violation| violation.rule)
            .collect();
        assert_eq!(rules, ["workspace-package", "workspace-package"]);
    }
}
