---
title: Workspace Crate Naming and Publishing
description: Names workspace crates so they never clash with third-party crates, and keeps internal crates from being published
category: code-quality
inclusion: fileMatch
fileMatchPattern: "**/Cargo.toml"
---

# Workspace Crate Naming and Publishing

## Core Principle

**Workspace crates are internal and are never published, so they must also never be confusable with a published crate.** A name that matches a third-party crate can silently resolve to the wrong package, and a missing `publish = false` lets an internal crate reach a registry by accident.

This document applies to any Rust workspace that ships binaries rather than libraries.

## Rules

You MUST follow these rules when adding or editing a workspace crate:

1. You MUST set `publish = false` once, in `[workspace.package]` of the root `Cargo.toml`, and every member MUST inherit it with `publish.workspace = true`. A member MUST NOT set its own `publish` value.
1. You MUST inherit `version`, `edition`, `rust-version`, `license`, and `repository` from `[workspace.package]` in every member.
1. You MUST reference every internal crate by path, through `[workspace.dependencies]`, and MUST NOT give an internal crate a registry version.
1. You MUST NOT give a crate a name equal to a crate in its resolved third-party dependency graph, or equal to a standard library crate (`core`, `alloc`, `std`, `test`, `proc_macro`).
1. You MUST give each crate one shared prefix (here `mitm-`), a name that states its single concern, and a directory under `crates/` with the same name.
1. You MUST add each new member to the `members` list of the root `Cargo.toml`.
1. You MUST distribute a binary as per-target executables attached to a release, and MUST NOT publish to a crate registry.
1. You MUST NOT require a crate name to be unique on a registry, since nothing is published.
1. You MAY keep a `cargo-fuzz` crate in `fuzz/` outside the Workspace (here `mitm-fuzz`). It is not a member, so the inheritance and member rules above do not reach it. It sets `publish = false` itself, and `cargo xtask check` does not check it.

## Enforcement in This Repository

`cargo xtask check` reports these rules by name:

- `workspace-package`: the root table declares the shared package fields.
- `inherit-package` and `inherit-dependency`: a member sets a shared field or dependency itself.
- `path-dependency`: an internal crate is referenced by anything but path.
- `crate-name`: a member name equals a third-party crate in the resolved graph or a standard library crate.
- `expected-crate`: a member is missing from, or not part of, the expected crate set.

## Before and After

### Package fields

```toml
# Before (crates/mitm-ca/Cargo.toml): the member declares its own metadata.
[package]
name = "mitm-ca"
version = "0.1.0"
edition = "2021"
publish = true

# After: the member inherits all of it from the root.
[package]
name = "mitm-ca"
version.workspace = true
edition.workspace = true
rust-version.workspace = true
publish.workspace = true
license.workspace = true
repository.workspace = true
```

### Root table

```toml
# After (root Cargo.toml): the only place that sets publish.
[workspace.package]
version = "0.1.0"
edition = "2024"
rust-version = "1.100"
# No Workspace crate is ever published to crates.io. Every member inherits this.
publish = false
```

### Internal references

```toml
# Before: an internal crate pulled by version, which resolves to a registry package.
mitm-ports = "0.1"

# After (root Cargo.toml): by path, then inherited in members.
mitm-ports = { path = "crates/mitm-ports" }
```

### Names

```text
Before: a crate named `ports` or `record`, which can equal a published crate and read as a third-party name.
After:  `mitm-ports`, `mitm-record`: a shared prefix and one concern each.
```

## What This Prevents

- **Accidental publication** of internal crates.
- **Name confusion** between a workspace crate and a registry crate.
- **Metadata drift** between members.
- **Registry resolution** of an internal dependency.

## Related Documents

- [Hexagonal Ports and Adapters](./hexagonal-ports-and-adapters.md)
- [Dependency Policy](./dependency-policy.md)
- [Semantic Versioning Standards](../workflows/semantic-versioning-standards.md)
