---
title: MITM Logger Crate Map and Denied Crates
description: "Lists every MITM Logger Workspace crate with its layer, the dependency directions that are allowed, and the Denied_Crate ban list with the files that enforce it"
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
1. You MUST NOT make a Wire_Crate depend on anything except `bytes` and, in test code, `proptest`. The per-crate allow list is `policy/allowed-deps.toml`.
1. You MUST NOT make a Domain_Core crate depend, directly or transitively, on an Adapter crate or on `mitm-logger`.
1. You MUST NOT make `mitm-spool` and `mitm-capture` depend on each other. Both take the Record types from `mitm-record`.
1. You MUST construct Adapters only in the `mitm-logger` binary crate.
1. You MUST NOT add a Denied_Crate to any `Cargo.toml`, including `[dev-dependencies]` and `[build-dependencies]`.
1. You MUST implement a capability that only a Denied_Crate offers inside a Workspace crate.
1. You MUST change the Denied_Crate line of `glossary.md` and the `deny` list of `deny.toml` in the same commit. `cargo xtask check` fails when they differ.
1. You MUST add a direct dependency to a crate only after adding it to that crate's entry in `policy/allowed-deps.toml`, with the purpose that Requirement 2 criterion 3 of the foundation spec permits.

## Crate Map

| Crate | Layer | Role |
|---|---|---|
| `mitm-http1` | Wire_Crate | HTTP/1.0 and HTTP/1.1 Passive_Parser |
| `mitm-http2` | Wire_Crate | HTTP/2 frames and HPACK Passive_Parser |
| `mitm-ws` | Wire_Crate | WebSocket frame Passive_Parser |
| `mitm-sse` | Wire_Crate | Server-Sent Events splitter |
| `mitm-ports` | Domain_Core | The Port traits: `Clock`, `FileSystem`, `WritableFile`, `ProxyTransport`, `TransportListener` |
| `mitm-record` | Domain_Core | Every Record type |
| `mitm-capture` | Domain_Core | Capture_Engine |
| `mitm-spool` | Domain_Core | Spool_Writer |
| `mitm-policy` | Domain_Core | Host_Filter and Redactor |
| `mitm-ca` | Adapter | CA_Provider: CA persistence, loading, export, fingerprint |
| `mitm-fs` | Adapter | The real filesystem Port |
| `mitm-clock` | Adapter | The system clock Port, the only crate that reads `Instant::now` |
| `mitm-intercept` | Adapter | Interceptor |
| `mitm-testkit` | Test doubles | In-memory Ports: `MemFs`, `FakeClock`, and an in-memory transport |
| `mitm-logger` | Binary | Composition root, command line, configuration, logging, signals |
| `xtask` | Tooling | `cargo xtask check`: layering, allow list, source scan, policy files |

`mitm-record` and `mitm-ports` are counted with the Domain_Core by `xtask`, which keeps the list in `DOMAIN_CRATES` and `ADAPTER_CRATES` of `xtask/src/graph.rs`. Change that list when this table changes.

`mitm-record` is a leaf: `xtask` (`record-dependencies`) allows it `bytes` and nothing else, and it does not depend on `mitm-ports`. The Passive_Parser contract is owned by Requirement 1 of the wire-http1 spec. Its steering is written when that spec's design.md is complete, under Requirement 6 criterion 1 of the foundation spec.

The dependency directions that hold:

```text
Wire_Crates  <-  mitm-capture  ->  mitm-record
                 mitm-capture  ->  mitm-ports
                 mitm-spool    ->  mitm-record, mitm-ports
                 mitm-policy   ->  mitm-ports
Adapters     ->  mitm-ports
mitm-logger  ->  Adapters, mitm-ports
mitm-testkit ->  mitm-ports
```

## Denied Crates

The authoritative list is the Denied_Crate line of `glossary.md`. At the time of writing it names these crates, which `deny.toml` bans:

- `h2`, `hyper`, `httparse`
- `hpack`, `loona-hpack`
- `tungstenite`, `tokio-tungstenite`, `fastwebsockets`
- `hudsucker`, `http-mitm-proxy`

The glossary also bans any other library that provides HTTP/1, HTTP/2, HPACK, WebSocket, or MITM proxy functionality. A name cannot be listed for such a library until it is known, so a reviewer applies that sentence to every new direct dependency.

Enforcement has three layers, and each one catches what the others cannot:

- `cargo deny check bans` reads `deny.toml` and checks the whole resolved graph, including dev and build dependencies. `deny.toml` never sets `exclude-dev`.
- `cargo xtask check` compares the glossary line with `deny.toml` and checks each crate's direct dependencies against `policy/allowed-deps.toml`.
- Review applies the "any other library" sentence.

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

### Before/After: Ban list edit

```text
Before: a new library name is added to deny.toml only. `cargo xtask check` reports deny-consistency.
After:  the name is added to the Denied_Crate line of glossary.md and to deny.toml in one commit.
```

## Related Documents

- [Overview](overview.md) - What MITM Logger is and how its specs are split
- [Glossary](glossary.md) - The Denied_Crate, Wire_Crate, Domain_Core, and Adapter definitions
- [CA and Configuration Conventions](ca-and-configuration.md) - The CA file layout and the exit statuses
