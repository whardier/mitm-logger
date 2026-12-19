//! Property test for `check_allow_list`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use proptest::prelude::*;

use crate::allow::{AllowEntry, AllowList};
use crate::allow_check::{CrateDeps, check_allow_list};

/// Small name pools force overlap between declared and listed dependencies.
fn dep_name() -> impl Strategy<Value = String> {
    "d[0-5]"
}

fn dep_set() -> impl Strategy<Value = BTreeSet<String>> {
    proptest::collection::btree_set(dep_name(), 0..6)
}

fn crate_name() -> impl Strategy<Value = String> {
    "c[0-3]"
}

fn manifests() -> impl Strategy<Value = Vec<CrateDeps>> {
    proptest::collection::btree_map(crate_name(), (dep_set(), dep_set()), 0..4).prop_map(|map| {
        map.into_iter()
            .map(|(name, (dependencies, dev_dependencies))| CrateDeps {
                manifest: PathBuf::from(format!("crates/{name}/Cargo.toml")),
                name,
                dependencies,
                dev_dependencies,
            })
            .collect()
    })
}

fn allow_list() -> impl Strategy<Value = AllowList> {
    proptest::collection::btree_map(crate_name(), (dep_set(), dep_set()), 0..4).prop_map(|map| {
        let entries: BTreeMap<String, AllowEntry> = map
            .into_iter()
            .map(|(name, (dependencies, dev_dependencies))| {
                (
                    name,
                    AllowEntry {
                        dependencies: dependencies.into_iter().collect(),
                        dev_dependencies: dev_dependencies.into_iter().collect(),
                    },
                )
            })
            .collect();
        AllowList { entries }
    })
}

/// The dependencies of `manifest` that its allow list entry does not list, as (kind, name).
fn expected_unlisted(manifest: &CrateDeps, allow: &AllowList) -> BTreeSet<(&'static str, String)> {
    let entry = allow.entries.get(&manifest.name);
    let mut unlisted = BTreeSet::new();
    for dependency in &manifest.dependencies {
        if !entry.is_some_and(|e| e.dependencies.contains(dependency)) {
            unlisted.insert(("a", dependency.clone()));
        }
    }
    for dependency in &manifest.dev_dependencies {
        if !entry.is_some_and(|e| e.dev_dependencies.contains(dependency)) {
            unlisted.insert(("a development", dependency.clone()));
        }
    }
    unlisted
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    // Feature: mitm-logger-foundation, Property 1: Allow list checker reports exactly the unlisted dependencies
    // **Validates: Requirements 2.4**
    #[test]
    fn reports_exactly_the_unlisted_dependencies(
        manifests in manifests(),
        allow in allow_list(),
    ) {
        let violations = check_allow_list(&manifests, &allow);

        // Each violation names its crate's manifest, the rule, the dependency kind and the dependency.
        let mut reported: BTreeMap<PathBuf, BTreeSet<(String, String)>> = BTreeMap::new();
        for violation in &violations {
            prop_assert_eq!(violation.rule.as_str(), "allow-list");
            let kind = if violation.message.contains("a development dependency ") {
                "a development"
            } else {
                "a"
            };
            let marker = format!("{kind} dependency ");
            let after = violation
                .message
                .split(&marker)
                .nth(1)
                .expect("message names the dependency");
            let dependency = after.split(' ').next().expect("dependency name").to_string();
            let inserted = reported
                .entry(violation.file.clone())
                .or_default()
                .insert((kind.to_string(), dependency));
            // No dependency is reported twice.
            prop_assert!(inserted);
        }

        for manifest in &manifests {
            let expected: BTreeSet<(String, String)> = expected_unlisted(manifest, &allow)
                .into_iter()
                .map(|(kind, name)| (kind.to_string(), name))
                .collect();
            let actual = reported.remove(&manifest.manifest).unwrap_or_default();
            prop_assert_eq!(actual, expected);
        }
        // No violation points at a file that is not a given manifest.
        prop_assert!(reported.is_empty());

        // Every dependency listed: no violations.
        let full = AllowList {
            entries: manifests
                .iter()
                .map(|m| {
                    (
                        m.name.clone(),
                        AllowEntry {
                            dependencies: m.dependencies.iter().cloned().collect(),
                            dev_dependencies: m.dev_dependencies.iter().cloned().collect(),
                        },
                    )
                })
                .collect(),
        };
        prop_assert!(check_allow_list(&manifests, &full).is_empty());
    }
}
