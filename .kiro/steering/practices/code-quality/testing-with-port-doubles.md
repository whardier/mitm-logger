---
title: Testing with In-Memory Port Doubles and Failure Injection
description: Verifies domain code with in-memory Ports, injected failures, a fake clock, and proptest properties
category: code-quality
inclusion: fileMatch
fileMatchPattern: "crates/**/tests/*.rs,crates/**/*_props*.rs,crates/mitm-testkit/**"
---

# Testing with In-Memory Port Doubles and Failure Injection

## Core Principle

**Domain tests run on in-memory Ports, so they open no socket, create no file, and read no clock, and they can make any Port call fail on demand.** A property test then checks that a rule holds for every generated input and for a failure at every step.

This document applies to any Rust workspace that uses ports and adapters. The verification plan of MITM_Logger (fuzz, conformance, integration, and crash tests) is in the `project/` steering and in each spec.

## Rules

You MUST follow these rules when writing tests:

1. You MUST test domain code with the doubles of the shared test-double crate (here `mitm-testkit`: `MemFs`, `FakeClock`, `MemTransport`). A domain test MUST NOT touch the real disk, network, or clock.
1. You MUST depend on the test-double crate only as a `dev-dependency`. No production crate depends on it.
1. You MUST add a double for each new Port in the same change as the Port, with the same failure semantics as the real Adapter. When a double and an Adapter differ, fix the double.
1. You MUST test an Adapter against the real facility in its own crate, using a temporary directory or a loopback address, and MUST NOT use the Adapter in domain tests.
1. You MUST drive time with `FakeClock::advance` and `FakeClock::set_wall`. A test MUST NOT call a real sleep.
1. You MUST cover every Port operation that can fail with failure injection (`MemFs::fail_on(op, nth)`), and assert both the error and the state left behind.
1. You MUST assert the call log (`MemFs::ops`, `MemFs::calls`) when a rule says an operation never happens, for example that loading never mutates.
1. You MUST write each universally quantified rule as a `proptest` property, and each specific example or edge case as a unit test. Both kinds MUST exist for new logic.
1. You MUST name the rule in a doc comment at the top of the test, with its requirement link in the form `**Validates: Requirements 3.9**`.
1. You MUST write generators that produce only valid input of the shape under test (`proptest::sample::select`, ranges, regex strategies), instead of filtering with `prop_assume!` after the fact.
1. You MUST NOT use mocks that return canned answers to make a test pass. A double keeps real state, such as a tree of files.
1. You MUST keep a property test deterministic. On a failure, record the shrunk counterexample, and MUST NOT retry until it passes.
1. You MUST use `current_thread` runtimes (`#[tokio::test]` or `Builder::new_current_thread`) in tests, so the order of tasks does not change between runs.

## Layout

| Kind | Location | Example |
|---|---|---|
| Unit test | `#[cfg(test)] mod tests` in the source file | `crates/mitm-ca/src/load.rs` |
| Property over private items | A `*_props*.rs` file with `#[cfg(test)] mod` in `lib` or `main` | `crates/mitm-logger/src/config_props_precedence.rs` |
| Property over a public API | `tests/prop_*.rs` | `crates/mitm-ca/tests/prop_init_failures.rs` |
| Double self-tests | `crates/mitm-testkit/tests/doubles.rs` | `memfs_fail_on_fires_on_exactly_the_nth_call` |

Name each property file after the rule it checks, and keep one property per file when the setup is large.

## Other Kinds of Verification

These rules cover the kinds of test that are not run on in-memory Ports. You MUST follow them when you add one.

1. You MUST test a compiled binary from `crates/<name>/tests/*.rs`, start it with `Command::new(env!("CARGO_BIN_EXE_<name>"))` against a `tempfile` directory and a temporary `HOME`, and check files, modes, standard output, standard error, and the exit status. A test that starts a long-running process MUST wait with a timeout and kill the child on drop.
1. You MUST test a signal by starting the process and sending the signal to its pid in a test of its own, and MUST NOT send a signal to the test process.
1. You MUST test a crash by injecting a failure at every step of the operation with `MemFs::fail_on`, and by checking that no partial state remains. An abrupt kill (SIGKILL) of a real process MAY be added for a rule that only a real process can show.
1. You MUST keep fuzz targets with `cargo-fuzz` in a `fuzz/` directory at the repository root that is not a Workspace member, one target per parser or decoder, named after the crate it exercises. A fuzz target MUST assert an invariant of its crate, and MUST NOT only check for a panic when an invariant exists. No target exists yet; the wire specs add them.
1. You MUST write a conformance test against the text of the standard (RFC examples and test vectors) or against an oracle written inside the Workspace. A conformance oracle MUST NOT be a Denied_Crate, even in `dev-dependencies`.

## Before and After

### Failure injection

```rust
// Before: only the success path is tested, so a failed sync leaves a half-written CA unnoticed.
let result = init_ca(&fs, &clock, &paths).await;
assert!(result.is_ok());

// After (crates/mitm-ca/tests/prop_init_failures.rs): fail the nth call of any operation,
// then check the error and that nothing partial remains.
fs.fail_on(op, calls_before + nth);
let result = init_ca(&fs, &clock, &paths).await;
// ...
prop_assert!(!fs.exists(&paths.key_file), "key file left behind");
prop_assert!(!fs.exists(&paths.cert_file), "certificate file left behind");
```

### Asserting that something never happens

```rust
// Before: the test checks the returned value only, so a stray write passes.
assert!(load_ca(&fs, &clock, &paths).await.is_ok());

// After (crates/mitm-ca/src/load.rs): the call log proves loading never mutates.
fn assert_no_mutation_since(fs: &MemFs, calls_before: usize) {
    for op in fs.ops().into_iter().skip(calls_before) {
        assert!(!MUTATING.contains(&op), "load_ca called {op:?}");
    }
}
```

### Time

```rust
// Before: a real sleep makes the test slow and flaky.
tokio::time::sleep(Duration::from_secs(60)).await;

// After (crates/mitm-testkit/tests/doubles.rs): the test moves the fake clock.
let clock = FakeClock::default();
// a spawned task awaits clock.sleep(Duration::from_secs(10))
clock.advance(Duration::from_secs(9)); // still pending
clock.advance(Duration::from_secs(1)); // now it completes
```

### Properties

```rust
// Before: one hand-picked example stands for the rule.
assert_eq!(resolve(Some(1), Some(2), 3), 1);

// After (crates/mitm-logger/src/config_props_precedence.rs): the rule holds for every combination.
proptest! {
    #[test]
    fn resolve_prefers_flag_then_file_then_default(
        flag in proptest::option::of(any::<u8>()),
        file in proptest::option::of(any::<u8>()),
        default in any::<u8>(),
    ) {
        let expected = match (flag, file) {
            (Some(value), _) => value,
            (None, Some(value)) => value,
            (None, None) => default,
        };
        prop_assert_eq!(resolve(flag, file, default), expected);
    }
}
```

### Generators

```rust
// Before: arbitrary strings, filtered afterward, so most cases are discarded.
any::<String>().prop_filter("absolute path", |s| s.starts_with('/'))

// After (crates/mitm-logger/src/config_props_precedence.rs): the strategy builds valid values.
fn abs_path() -> impl Strategy<Value = PathBuf> {
    "[a-z0-9]{1,8}(/[a-z0-9]{1,8}){0,3}".prop_map(|rest| PathBuf::from(format!("/{rest}")))
}
```

## What This Prevents

- **Slow or flaky tests** from real disks, sockets, and sleeps.
- **Untested failure paths**, the ones that leave partial state behind.
- **Silent side effects** that a returned value does not show.
- **Doubles that drift** from the real Adapter.
- **Properties that pass vacuously** because a filter discards most inputs.

## Related Documents

- [Hexagonal Ports and Adapters](./hexagonal-ports-and-adapters.md)
- [Dependency Policy](./dependency-policy.md)
- [Code Review Standards](./code-review-standards.md)
- [Error Handling Standards](./error-handling-standards.md)
