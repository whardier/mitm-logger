---
title: Hexagonal Ports and Adapters in a Rust Workspace
description: Keeps domain logic independent of the network, filesystem, and clock by routing all three through Port traits implemented by Adapter crates
category: code-quality
inclusion: fileMatch
fileMatchPattern: "crates/**/*.rs,crates/**/Cargo.toml"
---

# Hexagonal Ports and Adapters in a Rust Workspace

## Core Principle

**Domain logic reaches the outside world only through Port traits, and only Adapter crates implement them.** A domain crate that cannot name a socket, a file, or a clock can be tested with in-memory doubles, run deterministically, and fuzzed without setup.

This document applies to any Rust workspace. The crate map of MITM_Logger is in the `project/` steering.

## Rules

You MUST follow these rules when adding or changing code in a workspace that uses ports and adapters:

1. You MUST declare each Port as a trait in one small crate that depends on nothing else first-party (here `mitm-ports`). You MUST NOT declare a Port inside the domain crate that uses it, because the Adapter and the test double would then depend on that domain crate.
1. You MUST reach the clock, the filesystem, and the network from domain code only through a Port. Domain code MUST NOT name `std::fs`, `tokio::fs`, `tokio::net`, `SystemTime::now`, `Instant::now`, `tokio::time`, or `std::thread::sleep` outside `#[cfg(test)]` code.
1. You MUST implement Ports in Adapter crates only. An Adapter crate MUST NOT contain domain decisions, and a domain crate MUST NOT depend, directly or transitively, on an Adapter crate or on the binary crate.
1. You MUST construct Adapters in the binary crate only, and pass them to domain code as generic parameters.
1. You MUST use generics with trait bounds (`F: FileSystem`) for Ports. You MUST NOT use `dyn` for a Port that returns `impl Future`, because such a trait is not object safe.
1. You MUST define a Port with the smallest surface its callers need, and MUST document each method's failure behavior (for example, which `io::ErrorKind` it returns).
1. You MUST keep one monotonic reading and one wall-clock reading separate in the clock Port. Ages and intervals use the monotonic reading, and timestamps written to output use the wall-clock reading.
1. You MUST put each new facility that touches the outside world behind a Port before using it in domain code, and add an in-memory double for it to the shared test-double crate in the same change.
1. You MUST NOT silence the architecture checks to land a change. A failing `cargo xtask check` means the boundary is crossed, so move the code instead.
1. You MUST run a long-lived Domain_Core task (here the Spool_Writer's dispatcher, Batch_Key, and journal tasks) with `tokio::spawn`, and MUST make each wait inside it go through `Clock::sleep` (an age limit is a `Clock::sleep` of the time left, measured with `Clock::monotonic`). It MUST NOT use `tokio::time`, because the fake clock then cannot drive the task, and a test would need a real sleep. The domain crate enables the `rt`, `sync`, and `macros` features of `tokio` only, so `tokio::time`, `tokio::fs`, and `tokio::net` are not even available to it. Only the clock Adapter (`mitm-clock`) calls `tokio::time::sleep`.
1. You MUST hold a lock that a Port returns (`FileSystem::Lock`) in a value that releases it when dropped, so that a task that ends, or a process that is killed, releases it without cleanup code.
1. You MUST add each Port method that a new facility needs to the Ports crate with its failure contract on the trait, and its double in the same change. The Spool_Writer added these `FileSystem` methods: `create_dir` (explicit mode, `AlreadyExists` and `NotFound`), `rename_no_replace` (`AlreadyExists`, `NotFound`, `CrossesDevices`), `read_dir` (`Ok(None)` for a missing directory), and `try_lock_exclusive` (`Ok(None)` when another holder has the lock), and `FileMeta` and `DirEntry` for them. `MemFs` implements each with the same errors, plus `set_device` to make `CrossesDevices` testable and `lock_held_elsewhere` to make the lock contested.
1. You MUST declare a trait that an Adapter calls and the domain implements (an inbound Port, here the tap of the relay) in the Ports crate too, because the Adapter cannot depend on the domain crate that implements it. You MUST make each method of such a trait synchronous and infallible when the Adapter must never wait for the domain, and MUST add a recording double for it to the test-double crate.

## Enforcement in This Repository

`cargo xtask check` runs these checks, and CI fails when one reports a violation:

- `domain-layering`: no domain crate depends on an Adapter crate or on `mitm-logger`.
- `domain-source-scan`: no domain source outside `#[cfg(test)]` names a forbidden facility. The scan is textual, so `use std::{fs}` is not seen. Reviewers cover that gap, so write the full path.
- `instant-now-only-in-clock`: only `mitm-clock` calls `Instant::now`.
- `record-dependencies` and `spool-capture-edge`: the Record crate depends only on `bytes` and `mitm-ports` (and on `proptest` in `[dev-dependencies]`), and `mitm-spool` and `mitm-capture` never depend on each other.

A Wire_Crate (here `mitm-http1`) sits outside this scheme and needs no Port. It takes bytes and returns events, and it depends on `bytes` only, so it cannot reach the clock, the filesystem, or the network at all. `domain-source-scan` does not list it. The `forbid-unsafe` and `instant-now-only-in-clock` checks reach it, and `passive-parser-contract.md` states the rest.

## Before and After

### Declaring a Port

```rust
// Before: the domain function opens a file itself and cannot be tested without a disk.
pub async fn load_ca(paths: &CaPaths) -> Result<LoadedCa, CaError> {
    let key = tokio::fs::read(&paths.key_file).await?;
    // ...
}

// After (crates/mitm-ca/src/load.rs): the filesystem and the clock arrive as Ports.
pub async fn load_ca<F: FileSystem, C: Clock>(
    fs: &F,
    clock: &C,
    paths: &CaPaths,
) -> Result<LoadedCa, CaError> {
    let key_meta = stat(fs, &paths.key_file).await?;
    // ...
}
```

### Describing failure in the Port

```rust
// Before: the caller guesses what a failed link means.
fn link(&self, from: &Path, to: &Path) -> impl Future<Output = io::Result<()>> + Send;

// After (crates/mitm-ports/src/lib.rs): the contract is stated on the trait.
/// Give `from` the additional name `to`. Fails with `AlreadyExists` instead of replacing.
fn link_no_replace(
    &self,
    from: &Path,
    to: &Path,
) -> impl Future<Output = io::Result<()>> + Send;
```

### Time

```rust
// Before: an age limit measured with the wall clock breaks when the system clock jumps.
let age = clock.now().duration_since(opened_at)?;

// After (crates/mitm-ports/src/lib.rs): ages use the monotonic reading.
fn monotonic(&self) -> Duration;
```

### Wiring

```rust
// Before: a domain crate constructs its own Adapter.
let fs = mitm_fs::RealFileSystem::new();

// After (crates/mitm-logger/src/main.rs): only the binary constructs Adapters.
let fs = RealFileSystem::new();
let clock = SystemClock::new();
```

## What This Prevents

- **Untestable domain code** that needs sockets, disk, or real time to run.
- **Dependency cycles** between domain and Adapter crates.
- **Flaky tests** from wall-clock reads and real sleeps.
- **Hidden I/O** that bypasses the failure injection of the test doubles.

## Related Documents

- [Dependency Policy](./dependency-policy.md)
- [Workspace Crate Naming and Publishing](./workspace-crates.md)
- [Testing with In-Memory Port Doubles](./testing-with-port-doubles.md)
- [Error Handling Standards](./error-handling-standards.md)
