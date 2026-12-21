---
title: Dependency Policy - What to Allow and What to Deny
description: States which dependencies a workspace may use, which it must never use, and how shared version tables are kept
category: code-quality
inclusion: fileMatch
fileMatchPattern: "**/Cargo.toml"
---

# Dependency Policy - What to Allow and What to Deny

## Core Principle

**A dependency is a decision made by a person, and this document says how to make it.** Nothing checks it mechanically. The author, the agent, and the reviewer apply the lists below, and ask when unsure.

The crate map of this project is in `project/crate-map.md`. The Denied_Crate term is defined in `project/glossary.md`.

## Deny

A Denied_Crate MUST NOT appear anywhere in the resolved dependency graph. That covers normal, build, and development dependencies, direct and transitive.

The Denied_Crate line of `project/glossary.md` is the authoritative list. It names `h2`, `hyper`, `httparse`, `hpack`, `loona-hpack`, `tungstenite`, `tokio-tungstenite`, `fastwebsockets`, `hudsucker`, and `http-mitm-proxy`.

It also covers any other library that provides HTTP/1, HTTP/2, HPACK, WebSocket, or MITM proxy functionality, even if no list names it. Judge by what the library does, not by its name.

- You MUST implement a capability that only a Denied_Crate offers inside a Workspace crate. You MUST NOT add the Denied_Crate to make a build pass.
- You MUST NOT add a Denied_Crate as a dev-dependency or build-dependency "just for tests".
- You MUST read `cargo tree` (for example `cargo tree -i <crate>` for a suspect name) when you add or upgrade a dependency, and confirm that the new transitive crates include no Denied_Crate. A new dependency that pulls one in is rejected, whatever it is used for.
- You MUST add a newly discovered Denied_Crate to the glossary line and to the list in `project/crate-map.md` in the same commit.

## Allow

A direct dependency is permitted only for one of these purposes:

- the async runtime (`tokio`, `tokio-util`)
- byte buffers (`bytes`)
- TLS (`rustls`, `tokio-rustls`, `rustls-platform-verifier`)
- certificate generation and parsing (`rcgen` and its X.509 helpers)
- compression codecs (`flate2`, `brotli`, `zstd`)
- command-line parsing
- configuration parsing
- structured logging
- file-system primitives for no-replace rename and durable flush
- test tooling

Where each of the Spool's dependencies sits:

- `zstd`, in `mitm-spool`, with `default-features = false` in the root table: the Batch_File compression codec.
- `libc`, in `mitm-fs` only (an Adapter): `renameat2` with `RENAME_NOREPLACE` on Linux and `renamex_np` with `RENAME_EXCL` on macOS, because the standard library has no rename that refuses to replace. All `unsafe` of the Workspace is in `crates/mitm-fs/src/rename.rs`, which alone allows `unsafe_code`; the crate root denies it. No Domain_Core crate and no binary depends on `libc`.
- `saphyr`, in `[dev-dependencies]` of `mitm-spool` only: an independent YAML 1.2 reader for tests. It pulls in `saphyr-parser`. It is test tooling and MUST NOT move to `[dependencies]`.
- `tempfile`, in `[dev-dependencies]` only: temporary directories for Adapter and binary tests.

Further rules:

- A Wire_Crate depends on `bytes` only, and on `proptest` in test code.
- The Spool_Writer writes YAML with a first-party emitter and depends on no YAML library outside test code. `saphyr` is allowed because a test reader must not share code with the writer it checks.
- You MUST NOT add a dependency for a few lines of code. Prefer the standard library or a small local function, and justify any new direct dependency in the commit message.

## When Unsure

If a dependency fits no purpose above, or you cannot tell whether a library provides protocol or proxy functionality, stop and ask the user. Do not add it first and explain later. An agent MUST NOT decide the question alone.

## Version and Feature Rules

1. You MUST declare every third-party version once, in `[workspace.dependencies]` of the root `Cargo.toml`, and inherit it in members with `name.workspace = true`. A member MUST NOT pin its own version.
1. You MUST declare first-party crates as path dependencies in `[workspace.dependencies]`, and MUST NOT reference them by version. You MUST add an entry only when a crate depends on it, because cargo's `unused_workspace_dependencies` and `unused_dependencies` lints fail `clippy -D warnings`, and MUST NOT declare a dependency in a manifest before the code uses it.
1. You MUST set `default-features = false` in the shared table for a crate whose default features reach beyond what the workspace needs, and MUST enable features per member (for example `tokio` with `rt` and `macros` in a domain crate, and `net`, `fs`, `time` in Adapters only).
1. The one exception to rules 1 and 2 is the `fuzz/` crate, which is outside the Workspace and cannot inherit from `[workspace.dependencies]`. It pins `libfuzzer-sys` with `=` in its own `Cargo.toml`, and names Wire_Crates by path. It adds no other dependency, and `cargo tree` run in `fuzz/` MUST show no Denied_Crate, because `cargo xtask check` does not look there.
1. You MUST list normal and build dependencies under `dependencies`, and test-only dependencies under `dev-dependencies`.
1. You MUST add a dependency to a member's manifest in the same change as the code that uses it, and not before. An unused `[dependencies]` entry fails `cargo clippy -D warnings` through the `unused_dependencies` lint, and an unused shared entry through `unused_workspace_dependencies`, so a task that adds `zstd` or `libc` ahead of its code cannot pass CI. Add the entry to the root table and to the member when the first line that uses it lands.
1. You MUST commit `Cargo.lock` for a workspace that ships a binary.

## Before and After

### Adding a dependency

```toml
# Before: a member pins its own version.
# crates/mitm-ca/Cargo.toml
[dependencies]
sha2 = "0.11"

# After: the version lives in the root table and the member inherits it.
[dependencies]
sha2.workspace = true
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

# After: kept in dev-dependencies.
[dev-dependencies]
proptest.workspace = true
```

## What This Prevents

- **Denied code arriving transitively** through an innocent-looking dependency.
- **Denied code in test code**, which later migrates into production.
- **Version drift** between members.
- **Unreviewed dependencies** that no one decided to add.
- **Layer leaks**, such as a domain crate gaining a network dependency through a feature flag.

## Related Documents

- [Hexagonal Ports and Adapters](./hexagonal-ports-and-adapters.md)
- [Workspace Crate Naming and Publishing](./workspace-crates.md)
- [Security Best Practices](../security/security-best-practices.md)
