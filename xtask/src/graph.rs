//! Layering checks over the resolved dependency graph (Requirement 1 criteria 6 and 16).
//!
//! The checks are pure functions of a [`Graph`], so tests can feed them small hand-built graphs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use cargo_metadata::{DependencyKind, Metadata};

use crate::report::Violation;

/// Domain_Core crates, plus the Record and Ports crates they are built on.
pub const DOMAIN_CRATES: &[&str] = &[
    "mitm-policy",
    "mitm-capture",
    "mitm-spool",
    "mitm-record",
    "mitm-ports",
];

/// Adapter crates, which Domain_Core crates must never reach.
pub const ADAPTER_CRATES: &[&str] = &["mitm-intercept", "mitm-ca", "mitm-fs", "mitm-clock"];

/// The binary crate, which Domain_Core crates must never reach.
pub const BINARY_CRATE: &str = "mitm-logger";

const RECORD_CRATE: &str = "mitm-record";
const RECORD_ALLOWED_DEPS: &[&str] = &["bytes", "mitm-ports"];
/// Crates that `mitm-record` may depend on in `[dev-dependencies]` only, for its tests.
const RECORD_ALLOWED_DEV_DEPS: &[&str] = &["proptest"];
const SPOOL_CRATE: &str = "mitm-spool";
const CAPTURE_CRATE: &str = "mitm-capture";

/// Package name to the names of its direct dependencies (normal, build, and dev).
pub type Graph = BTreeMap<String, BTreeSet<String>>;

/// Builds the graph from the resolved part of `cargo metadata`.
pub fn from_metadata(metadata: &Metadata) -> Graph {
    let names: BTreeMap<_, _> = metadata
        .packages
        .iter()
        .map(|package| (&package.id, package.name.to_string()))
        .collect();
    let mut graph = Graph::new();
    let Some(resolve) = &metadata.resolve else {
        return graph;
    };
    for node in &resolve.nodes {
        let Some(name) = names.get(&node.id) else {
            continue;
        };
        let deps = node
            .deps
            .iter()
            .filter_map(|dep| names.get(&dep.pkg).cloned())
            .collect();
        graph.insert(name.clone(), deps);
    }
    graph
}

/// Package name to the names of the direct dependencies that it uses only as development
/// dependencies (every dependency kind of the edge is `dev`).
pub fn dev_only_from_metadata(metadata: &Metadata) -> Graph {
    let names: BTreeMap<_, _> = metadata
        .packages
        .iter()
        .map(|package| (&package.id, package.name.to_string()))
        .collect();
    let mut graph = Graph::new();
    let Some(resolve) = &metadata.resolve else {
        return graph;
    };
    for node in &resolve.nodes {
        let Some(name) = names.get(&node.id) else {
            continue;
        };
        let deps = node
            .deps
            .iter()
            .filter(|dep| {
                !dep.dep_kinds.is_empty()
                    && dep
                        .dep_kinds
                        .iter()
                        .all(|info| info.kind == DependencyKind::Development)
            })
            .filter_map(|dep| names.get(&dep.pkg).cloned())
            .collect();
        graph.insert(name.clone(), deps);
    }
    graph
}

/// Every crate reachable from `start` by one or more edges.
pub fn reachable(graph: &Graph, start: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut pending = vec![start.to_string()];
    while let Some(current) = pending.pop() {
        let Some(deps) = graph.get(&current) else {
            continue;
        };
        for dep in deps {
            if seen.insert(dep.clone()) {
                pending.push(dep.clone());
            }
        }
    }
    seen
}

/// Runs the layering checks. `dev_only` holds the dependencies that each crate uses only as
/// development dependencies, and `manifest_of` maps a crate name to its `Cargo.toml` path.
pub fn check_graph(
    graph: &Graph,
    dev_only: &Graph,
    manifest_of: impl Fn(&str) -> PathBuf,
) -> Vec<Violation> {
    let mut violations = Vec::new();

    for &domain in DOMAIN_CRATES {
        let reach = reachable(graph, domain);
        for forbidden in ADAPTER_CRATES.iter().copied().chain([BINARY_CRATE]) {
            if reach.contains(forbidden) {
                violations.push(Violation::new(
                    manifest_of(domain),
                    "domain-layering",
                    format!(
                        "domain crate {domain} depends, directly or transitively, on {forbidden}"
                    ),
                ));
            }
        }
    }

    if let Some(deps) = graph.get(RECORD_CRATE) {
        for dep in deps {
            let is_dev_only = dev_only
                .get(RECORD_CRATE)
                .is_some_and(|deps| deps.contains(dep));
            let allowed = RECORD_ALLOWED_DEPS.contains(&dep.as_str())
                || (is_dev_only && RECORD_ALLOWED_DEV_DEPS.contains(&dep.as_str()));
            if !allowed {
                violations.push(Violation::new(
                    manifest_of(RECORD_CRATE),
                    "record-dependencies",
                    format!(
                        "{RECORD_CRATE} depends on {dep}, but may depend only on bytes and \
                         mitm-ports, and on proptest in [dev-dependencies]"
                    ),
                ));
            }
        }
    }

    for (from, to) in [(SPOOL_CRATE, CAPTURE_CRATE), (CAPTURE_CRATE, SPOOL_CRATE)] {
        if reachable(graph, from).contains(to) {
            violations.push(Violation::new(
                manifest_of(from),
                "spool-capture-edge",
                format!("{from} depends, directly or transitively, on {to}"),
            ));
        }
    }

    violations
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(edges: &[(&str, &[&str])]) -> Graph {
        edges
            .iter()
            .map(|(name, deps)| {
                (
                    (*name).to_string(),
                    deps.iter().map(|dep| (*dep).to_string()).collect(),
                )
            })
            .collect()
    }

    fn rules(graph: &Graph) -> Vec<String> {
        rules_with_dev(graph, &Graph::new())
    }

    fn rules_with_dev(graph: &Graph, dev_only: &Graph) -> Vec<String> {
        check_graph(graph, dev_only, |name| PathBuf::from(name))
            .into_iter()
            .map(|violation| format!("{}:{}", violation.rule, violation.file.display()))
            .collect()
    }

    #[test]
    fn clean_graph_passes() {
        let clean = graph(&[
            ("mitm-logger", &["mitm-fs", "mitm-spool"]),
            ("mitm-fs", &["mitm-ports"]),
            ("mitm-spool", &["mitm-record", "mitm-ports"]),
            ("mitm-capture", &["mitm-record"]),
            ("mitm-record", &["bytes", "mitm-ports"]),
            ("mitm-ports", &[]),
        ]);
        assert!(rules(&clean).is_empty());
    }

    #[test]
    fn record_depending_on_spool_capture_or_an_adapter_is_reported() {
        for forbidden in ["mitm-spool", "mitm-capture", "mitm-fs"] {
            let bad = graph(&[
                ("mitm-record", &["mitm-ports", forbidden]),
                (forbidden, &[]),
                ("mitm-ports", &[]),
            ]);
            assert!(
                rules(&bad).contains(&"record-dependencies:mitm-record".to_string()),
                "{forbidden} not reported"
            );
        }
    }

    #[test]
    fn record_may_use_proptest_only_as_a_dev_dependency() {
        let with_proptest = graph(&[
            ("mitm-record", &["bytes", "mitm-ports", "proptest"]),
            ("proptest", &[]),
        ]);
        let dev = graph(&[("mitm-record", &["proptest"])]);
        assert!(rules_with_dev(&with_proptest, &dev).is_empty());
        // A normal or build dependency on proptest is still reported.
        assert_eq!(rules(&with_proptest), ["record-dependencies:mitm-record"]);
    }

    #[test]
    fn record_dev_dependency_other_than_proptest_is_reported() {
        let bad = graph(&[("mitm-record", &["bytes", "serde"])]);
        let dev = graph(&[("mitm-record", &["serde"])]);
        assert_eq!(
            rules_with_dev(&bad, &dev),
            ["record-dependencies:mitm-record"]
        );
    }

    #[test]
    fn transitive_adapter_dependency_is_reported() {
        let bad = graph(&[
            ("mitm-policy", &["helper"]),
            ("helper", &["mitm-fs"]),
            ("mitm-fs", &[]),
        ]);
        assert_eq!(rules(&bad), ["domain-layering:mitm-policy"]);
    }

    #[test]
    fn record_extra_dependency_and_spool_capture_edge_are_reported() {
        let bad = graph(&[
            ("mitm-record", &["bytes", "serde"]),
            ("mitm-spool", &["mitm-capture"]),
            ("mitm-capture", &[]),
        ]);
        assert_eq!(
            rules(&bad),
            [
                "record-dependencies:mitm-record",
                "spool-capture-edge:mitm-spool"
            ]
        );
    }
}
