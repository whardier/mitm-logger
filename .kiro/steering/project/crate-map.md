---
title: MITM Logger Crate Map and Denied Crates
description: "Lists every MITM Logger Workspace crate with its layer, the dependency directions that are allowed, and the Denied_Crate list"
category: project
tags:
inclusion: always
applicableTo:
version: 1.0.0
---

## Core Principle

**Every Workspace crate has exactly one layer, and the layer decides what it may depend on.** Wire_Crates know only bytes. The Domain_Core knows the Ports. Adapters implement Ports. Only the binary connects them. A Denied_Crate never enters the dependency graph, in any crate, in any dependency kind.

The general rules behind this map are in `practices/`. This file holds only what is specific to MITM_Logger.

## RULES

1. You MUST place a new Workspace crate in one row of the crate map below, and add the row in the same commit as the crate.
1. You MUST NOT make a Wire_Crate depend on anything except `bytes` and, in test code, `proptest`.
1. You MUST NOT make a Domain_Core crate depend, directly or transitively, on an Adapter crate or on `mitm-logger`.
1. You MUST NOT make `mitm-spool` and `mitm-capture` depend on each other. Both take the Record types from `mitm-record`.
1. You MUST construct Adapters only in the `mitm-logger` binary crate.
1. You MUST NOT add a Denied_Crate to any `Cargo.toml`, including `[dev-dependencies]` and `[build-dependencies]`.
1. You MUST implement a capability that only a Denied_Crate offers inside a Workspace crate.
1. You MUST change the Denied_Crate line of `glossary.md` and the list under Denied Crates below in the same commit.
1. You MUST add a direct dependency only for a purpose that Requirement 2 criterion 3 of the foundation spec permits, as `practices/code-quality/dependency-policy.md` states, and MUST ask when unsure.

## Crate Map

| Crate | Layer | Role |
|---|---|---|
| `mitm-http1` | Wire_Crate | HTTP/1.0 and HTTP/1.1 Passive_Parser |
| `mitm-http2` | Wire_Crate | HTTP/2 frames and HPACK Passive_Parser |
| `mitm-ws` | Wire_Crate | WebSocket frame Passive_Parser |
| `mitm-sse` | Wire_Crate | Server-Sent Events splitter |
| `mitm-ports` | Domain_Core | The Port traits: `Clock`, `FileSystem`, `WritableFile`, `ProxyTransport`, `TransportListener`, and the shared host types `NormalizedHost`, `HostError`, and `is_plain_dns_name`, in `target.rs` |
| `mitm-record` | Domain_Core | Every Record type; re-exports `NormalizedHost` from `mitm-ports` |
| `mitm-capture` | Domain_Core | Capture_Engine |
| `mitm-spool` | Domain_Core | Spool_Writer: layout, batching, YAML Elements, zstd compression, payload files, journal, startup and crash recovery. Depends on `mitm-ports`, `mitm-record`, `tokio`, `tracing`, and `zstd` |
| `mitm-policy` | Domain_Core | Host_Filter and Redactor |
| `mitm-ca` | Adapter | CA_Provider: CA persistence, loading, export, fingerprint |
| `mitm-fs` | Adapter | The real filesystem Port |
| `mitm-clock` | Adapter | The system clock Port, the only crate that reads `Instant::now` |
| `mitm-intercept` | Adapter | Interceptor |
| `mitm-testkit` | Test doubles | In-memory Ports: `MemFs`, `FakeClock`, and an in-memory transport |
| `mitm-logger` | Binary | Composition root, command line, configuration, logging, signals. Also has an empty `src/lib.rs`, only so that its self dev-dependency (which enables the `test-support` feature) has a library target |
| `xtask` | Tooling | `cargo xtask check`: layering, source scan, manifest and gitignore checks |

The `fuzz/` directory at the repository root holds one more crate, `mitm-fuzz`, which has no row in the table because it is not a Workspace member. It has its own `[workspace]` table, its own `Cargo.lock`, and one `cargo-fuzz` target per Wire_Crate (`fuzz/fuzz_targets/http1.rs` for `mitm-http1`). It depends on `libfuzzer-sys` (purpose "test tooling") and on the Wire_Crates it exercises, by path, and on nothing else. `cargo xtask check` reads the Workspace only, so it does not see this crate: a reviewer checks its `Cargo.toml` against this paragraph and runs `cargo tree` in `fuzz/` to look for a Denied_Crate. A new Wire_Crate adds a target here, as `passive-parser-contract.md` requires.

`mitm-record` and `mitm-ports` are counted with the Domain_Core by `xtask`, which keeps the list in `DOMAIN_CRATES` and `ADAPTER_CRATES` of `xtask/src/graph.rs`. Change that list when this table changes.

`mitm-record` depends on `bytes` and on `mitm-ports`, and on nothing else except `proptest` in `[dev-dependencies]`, for its property tests: it may use the Ports crate for shared host types, which is why `NormalizedHost` is defined once in `mitm-ports` and re-exported by `mitm-record`. It uses no Port trait. `mitm-spool` takes the Record types from `mitm-record` and the Ports from `mitm-ports`, and depends on no Adapter and not on `mitm-capture`. Its `test-support` feature enables `SpoolHandle::flush_for_test` and is turned on only by dev-dependencies. The `record-dependencies` check of `xtask` allows exactly those two as normal and build dependencies (`RECORD_ALLOWED_DEPS` in `xtask/src/graph.rs`), allows `proptest` as a dev-only dependency (`RECORD_ALLOWED_DEV_DEPS`; a normal or build dependency on it is still reported), and reports any other dependency, including `mitm-spool`, `mitm-capture`, and an Adapter. The Passive_Parser contract is owned by Requirement 1 of the wire-http1 spec. It is recorded in [Passive Parser Contract](passive-parser-contract.md), written when that spec's design.md was completed, under Requirement 6 criterion 1 of the foundation spec.

The dependency directions that hold:

```text
Wire_Crates  <-  mitm-capture  ->  mitm-record
                 mitm-capture  ->  mitm-ports
                 mitm-record   ->  mitm-ports   (shared host types only)
                 mitm-spool    ->  mitm-record, mitm-ports
                 mitm-policy   ->  mitm-ports
Adapters     ->  mitm-ports
mitm-logger  ->  Adapters, mitm-ports
mitm-testkit ->  mitm-ports
```

## Denied Crates

The authoritative list is the Denied_Crate line of `glossary.md`. At the time of writing it names these crates:

- `h2`, `hyper`, `httparse`
- `hpack`, `loona-hpack`
- `tungstenite`, `tokio-tungstenite`, `fastwebsockets`
- `hudsucker`, `http-mitm-proxy`

The glossary also denies any other library that provides HTTP/1, HTTP/2, HPACK, WebSocket, or MITM proxy functionality. A name cannot be listed for such a library until it is known.

A reviewer applies that sentence to every new direct dependency, and checks `cargo tree` for Denied_Crates among its transitive dependencies. Dev and build dependencies count. The rules are in `practices/code-quality/dependency-policy.md`.

## Simple Examples

### Before/After: Placing a dependency

```toml
# Before: the HTTP/1 parser takes a parsing crate (httparse is a Denied_Crate, and a Wire_Crate
# may depend on bytes only).
# crates/mitm-http1/Cargo.toml
[dependencies]
bytes.workspace = true
httparse = "1"

# After: the parser stays self-built.
[dependencies]
bytes.workspace = true
```

### Before/After: Where an Adapter is built

```rust
// Before: mitm-capture builds the real filesystem itself, so it depends on mitm-fs.
use mitm_fs::RealFileSystem;
let fs = RealFileSystem::new();

// After: mitm-capture is generic over the Port, and the binary passes the Adapter in.
// crates/mitm-logger/src/main.rs
let fs = RealFileSystem::new();
let clock = SystemClock::new();
commands::ca_init(&fs, &clock, &paths, &mut stdout).await?;
```

### Before/After: Denied_Crate list edit

```text
Before: a new library name is added to the list in crate-map.md only.
After:  the name is added to the Denied_Crate line of glossary.md and to crate-map.md in one commit.
```

## Related Documents

- [Overview](overview.md) - What MITM Logger is and how its specs are split
- [Glossary](glossary.md) - The Denied_Crate, Wire_Crate, Domain_Core, and Adapter definitions
- [CA and Configuration Conventions](ca-and-configuration.md) - The CA file layout and the exit statuses
- [Passive Parser Contract](passive-parser-contract.md) - The `push`/`end` shape and anomaly-versus-error rule every Wire_Crate follows
- [README Upkeep](readme-upkeep.md) - A change to the crate map updates the Workspace layout in `README.md`
