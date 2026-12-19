---
title: Dependency Policy with cargo-deny and Allow Lists
description: Keeps the dependency graph small and intentional with a ban list, a per-crate allow list, and shared version tables
category: code-quality
inclusion: fileMatch
fileMatchPattern: "**/Cargo.toml,deny.toml,policy/*.toml"
---

# Dependency Policy with cargo-deny and Allow Lists

## Core Principle

**A dependency is a decision, and the decision is written down where CI can check it.** A ban list stops crates the project must never use, anywhere in the graph. A per-crate allow list stops a crate from gaining a direct dependency by accident.

This document applies to any Rust workspace. The crates this project bans and its crate map are in the `project/` steering.

## Rules

You MUST follow these rules when adding, changing, or removing a dependency:

1. You MUST declare every third-party version once, in `[workspace.dependencies]` of the root `Cargo.toml`, and inherit it in members with `name.workspace = true`. A member MUST NOT pin its own version.
1. You MUST declare first-party crates as path dependencies in `[workspace.dependencies]`, and MUST NOT reference them by version.
1. You MUST set `default-features = false` in the shared table for a crate whose default features reach beyond what the workspace needs, and MUST enable features per member (for example `tokio` with `rt` and `macros` in a domain crate, and `net`, `fs`, `time` in Adapters only).
1. You MUST add a direct dependency to the crate's entry in `policy/allowed-deps.toml` in the same commit that adds it to `Cargo.toml`. A crate with no entry may depend on nothing.
1. You MUST list normal and build dependencies under `dependencies`, and test-only dependencies under `dev-dependencies`.
1. You MUST keep the ban list in `deny.toml`, and MUST NOT set `exclude-dev`, so bans apply to dev and build dependencies as well.
1. You MUST run `cargo deny check bans` in CI and fail the build on any hit.
1. You MUST NOT remove or weaken a ban to make a build pass. If a required capability exists only in a banned crate, implement it inside a workspace crate.
1. You MUST NOT add a dependency for a few lines of code. Prefer the standard library or a small local function, and justify any new direct dependency in the commit message.
1. You MUST commit `Cargo.lock` for a workspace that ships a binary.

## What Each File Does

| File | Question it answers | Checked by |
|---|---|---|
| `deny.toml` | Is any banned crate anywhere in the resolved graph? | `cargo deny check bans` |
| `policy/allowed-deps.toml` | Does this crate declare only the direct dependencies it is allowed? | `cargo xtask check` (`allow-list`) |
| Root `Cargo.toml` | Which version and features does the workspace use? | `cargo xtask check` (`inherit-dependency`, `inherit-package`) |

The two files overlap on purpose. The ban list sees transitive dependencies and the allow list does not. The allow list sees a new direct dependency that nothing bans and the ban list does not.

## Before and After

### Adding a dependency

```toml
# Before: a member pins its own version and the allow list is not updated.
# crates/mitm-ca/Cargo.toml
[dependencies]
sha2 = "0.11"

# After: the version lives in the root table, the member inherits it,
# and policy/allowed-deps.toml lists it.
# crates/mitm-ca/Cargo.toml
[dependencies]
sha2.workspace = true

# policy/allowed-deps.toml
[mitm-ca]
dependencies = ["mitm-ports", "rcgen", "x509-parser", "pem", "sha2", "time"]
```

### Features

```toml
# Before: every crate gets tokio's default features, including net and fs.
tokio = "1.54"

# After (root Cargo.toml): the shared entry enables nothing, and members opt in.
tokio = { version = "1.54", default-features = false }

# crates/mitm-ca/Cargo.toml, test code only
[dev-dependencies]
tokio = { workspace = true, features = ["rt", "macros"] }
```

### Test-only dependencies

```toml
# Before: a test helper listed as a normal dependency, so it ships in the binary.
[dependencies]
proptest.workspace = true

# After (policy/allowed-deps.toml): kept in dev-dependencies.
[mitm-http1]
dependencies = ["bytes"]
dev-dependencies = ["proptest"]
```

### Ban list

```toml
# Before: bans skip test code.
[graph]
exclude-dev = true

# After (deny.toml): dev and build dependencies are checked too.
[graph]
all-features = true

[bans]
multiple-versions = "allow"
deny = [
    { crate = "h2" },
    { crate = "hyper" },
]
```

## What This Prevents

- **Banned code arriving transitively** through an innocent-looking dependency.
- **Banned code in test code**, which later migrates into production.
- **Version drift** between members.
- **Unreviewed dependencies** that no one decided to add.
- **Layer leaks**, such as a domain crate gaining a network dependency through a feature flag.

## Related Documents

- [Hexagonal Ports and Adapters](./hexagonal-ports-and-adapters.md)
- [Workspace Crate Naming and Publishing](./workspace-crates.md)
- [Security Best Practices](../security/security-best-practices.md)
