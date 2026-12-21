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
1. You MUST test a crash by injecting a failure at every step of the operation with `MemFs::fail_on`, and by checking that no partial state remains. For a rule about what a restart finds, you MUST also sweep every kill point with a crash image (see Crash Images and Kill Points). An abrupt kill (SIGKILL) of a real process MAY be added for a rule that only a real process can show (see Real-Kill Tests).
1. You MUST keep fuzz targets with `cargo-fuzz` in a `fuzz/` directory at the repository root that is not a Workspace member, one target per parser or decoder, named after the crate it exercises. A fuzz target MUST assert an invariant of its crate, and MUST NOT only check for a panic when an invariant exists.
1. You MUST commit only hand-named seeds in a fuzz corpus, and MUST list the 40-hexadecimal-character files that libFuzzer writes in `fuzz/.gitignore`, so that a run does not add hundreds of unnamed files to a commit. A crash input that the fuzzer finds becomes a named regression seed (see Regression Seeds), and the fuzz artifact itself is not committed.
1. You MUST run each fuzz target in CI for a fixed time, on the nightly toolchain that `cargo-fuzz` needs, in a job of its own, and MUST upload the crash artifacts when the job fails. The `fuzz` job of `.github/workflows/ci.yml` runs `cargo fuzz run http1 -- -max_total_time=60 -timeout=10` from the seed corpus in `fuzz/corpus/http1`.
1. You MUST write a conformance test against the text of the standard (RFC examples and test vectors) or against an oracle written inside the Workspace. A conformance oracle MUST NOT be a Denied_Crate, even in `dev-dependencies`.

## Crash Images and Kill Points

These rules cover a component that must leave a recoverable state at every step, here the Spool_Writer. The helpers are in `crates/mitm-spool/tests/support/crash.rs` and `workload.rs`.

1. You MUST model a kill at a point with `MemFs::freeze_after(n)`: after `n` more Port calls, every call fails with `ErrorKind::Other`, is not logged, and changes nothing. You MUST NOT model a kill by dropping the task or by a panic, because the component would then run its own cleanup.
1. You MUST then take the state a restart sees with `MemFs::crash_image(kind)`, which returns a new `MemFs` with an empty call log, no planned failures, no hook, no freeze, and no locks. `CrashKind::Process` keeps the whole tree, as when a process dies on a running host. `CrashKind::PowerLoss` keeps only file bytes that were `sync_all`ed and directory entries that were made durable with `sync_dir`, so a missing flush shows up as a missing file or empty contents.
1. You MUST sweep every kill point and not a chosen few: run the workload once to count its calls (`total_calls`), then once for each `n` in `0..=total` (`for_each_kill_point`, called once for each `CrashKind`), and check the invariants on each. Start a new component on the image (`restart`) and check them again, because recovery is part of the rule.
1. You MUST make the workload deterministic, so that call `n` is the same call in every run: a `FakeClock`, a fixed `RunId` and pid, a `current_thread` runtime, and `SpoolHandle::flush_for_test` or a shutdown to wait for the writer's tasks instead of a sleep. You MUST start the restart with the clock of the earlier run (`restart` takes the previous `Outcome`), so that time does not go backwards.
1. You MUST inject latency or a cross-task interleaving with `MemFs::on_call(hook)`. The hook sees each call, frozen calls included, before the call is logged or executed, and runs outside the state lock, so it may read the inspection helpers of the `MemFs` and call `FakeClock::advance`. A later `on_call` replaces the earlier hook, and the hook is not copied into a crash image. You MUST NOT make a hook sleep.

## Real-Kill Tests

1. You MUST keep a real SIGKILL test for a rule that a crash image cannot show: that a real process on a real filesystem leaves what the image predicts. Put it in `crates/<binary>/tests/` (here `spool_crash.rs`).
1. You MUST write the test so that the test binary re-executes itself as the child (`std::env::current_exe()` with an environment variable that selects a kill point), so that the child needs no second binary and runs the same code as the test.
1. You MUST stop the child at the kill point with a wrapper `FileSystem` over the real one (`CrashFs`), which forwards every method and associated type, and at the selected call prints a marker line (`KILLPOINT <name>`) and blocks forever. The parent reads the marker from the child's standard output (the libtest harness may print `test <name> ... ` on the same line, so look for the marker inside the line) and then calls `Child::kill` and `Child::wait`, and asserts that the exit status is signal 9. The test then needs neither `libc` nor `unsafe`, and kills at the exact call and not at a guessed time.
1. You MUST make the parent check, on the directory the child left, the same invariants that the sweep checks on an image, then start a new component on it and check them again. You MUST also compare any file that must be left unchanged byte for byte with a copy taken before the kill.
1. You MUST give the child's entry point a watchdog thread that exits the process after a fixed time (`CHILD_WATCHDOG`), so that a parent that fails before it kills the child leaves no process behind, and MUST make the entry point do nothing when the selecting environment variable is unset, so that a normal `cargo test` run passes through it.

## Independent Readers

1. You MUST read back what a writer wrote with a reader that shares no code with the writer, so that an error in the writer's own format rules is not repeated by its test. For the YAML of a Batch_File you MUST parse it with two readers: a strict reader written in the test support (`support/yaml12_strict.rs`), which rejects whatever the writer must never emit, and `saphyr` (`support/yaml12_saphyr.rs`), a third-party YAML 1.2 core-schema parser, and MUST require that both give the same tree. Only `saphyr` is a third-party reader, and it appears in `[dev-dependencies]` only.
1. You MUST read a Journal_File the way a Consumer does (`support/journal_reader.rs`): ignore an unterminated final fragment, find a Journal_File by its 26-character timestamp prefix whatever its suffix, and class it final exactly when a later one exists. The test reader MUST NOT call the writer's name-building or parsing functions for this.
1. You MUST check the reader against the writer's reference output (`tests/reference_elements.rs` and the fixture) so that a drift in either one fails a test, and MUST test the readers themselves (`yaml12_strict.rs`, `yaml12_saphyr_smoke.rs`), so that a reader fault is not mistaken for a writer fault.

## Model-Based Parser Tests

A parser test needs an oracle, and the oracle MUST NOT be a second parser. These rules give the oracle for a Passive_Parser-style crate that turns bytes into events. They live in one support module, `crates/mitm-http1/tests/support/mod.rs`, which each test file includes with `mod support;`.

1. You MUST generate a structured message (the model), write it to bytes, and compute the expected events from the model, never from the bytes. `support::Message` holds the start line, fields, body or chunk list, and trailers. `support::write_message` renders it, and `support::expected_events` and `support::render` give the events the parser should emit.
1. You MUST make the writer record every deviation it injects (`support::Mark`, returned in `support::Wire`), with its byte offset, so the oracle knows the expected anomalies without scanning the bytes. `support::inject` adds exactly one `support::Deviation` to a message and returns the `WireOptions` that write it.
1. You MUST write strategies that produce only valid models, for example a response to `HEAD` or a 204 always carries `Body::Empty`, so the oracle never has to guess what a model means.
1. You MUST compare events after canonicalization, and per direction. `support::canonical` merges consecutive body-data events of one message, because a parser that streams emits body bytes as they arrive and only the merged form is independent of how the input was split. `support::canonical_by_direction` returns the client and server lists separately, because the order of events across two directions legitimately depends on the order of the calls.
1. You MUST test split invariance and interleaving invariance with one runner. `support::run_split` cuts each direction at generated points (`support::split_bytes`, where each cut is taken modulo `len + 1`, so any list of `usize` is a valid plan and shrinks well), orders the pieces with a generated list of booleans (`support::interleave`), feeds one parser, and calls `end` for each direction.
1. You MUST compare the whole-slice run with the model as well as with the split run (`prop_split_invariance.rs`), so that a split run cannot agree with a wrong baseline.
1. You MUST keep a model-based test a `proptest` property named for the rule, and keep the support module itself tested (`crates/mitm-http1/tests/support_unit.rs`), so that an oracle fault is not mistaken for a parser fault.

### Regression Seeds

1. You MUST keep each input that once broke the parser as a binary seed in `tests/regressions/`, and replay every seed from one test (`crates/mitm-http1/tests/regressions.rs`) that asserts the invariants of the fuzz target (the call returns, the buffer bound holds, no event follows an `Error` of its direction). A new finding then needs a file and no code.
1. You MUST name a seed `<name>.c2s.bin` or `<name>.s2c.bin` for the direction it was found in, and `<name>.bin` when it has no direction. The replay sends every seed into each direction alone, once whole and once one byte at a time, and when both a `.c2s.bin` and a `.s2c.bin` of one name exist it also sends the two together as one conversation, in both orders.
1. You MUST commit the `*.proptest-regressions` files that `proptest` writes beside a property file (for example `crates/mitm-http1/tests/prop_pairing.proptest-regressions`), because `proptest` replays them before it generates new cases. You MUST NOT edit or delete an entry to make a run pass. When the counterexample is worth a name, also add it as a seed.

### Conformance Vectors

1. You MUST write each vector by hand from the text of the standard, one file per example, named for its section (`req-3.2.1-origin-form.http`, `res-7.1.2-trailers.http`), and index them in `tests/vectors/README.md` with the section each comes from. The expected events are written out by hand in the test (`conformance.rs`) too. No file is produced by, or checked against, a third-party library.
1. You MUST replay each vector whole, one byte at a time, and with the other direction first, and require the same events each time.

## Network and TLS Tests

These rules cover an Adapter that runs a protocol such as TLS over the transport Port.

1. You MUST run the whole pipeline, TLS included, over the in-memory transport (`MemTransport` with `DuplexStream` streams) in property tests. TLS is a library over a stream, so only the sockets are replaced.
1. You MUST build a test PKI inside the test crate (`tests/support/mod.rs`) with the certificate generation crate the project already uses, and MUST NOT depend on a certificate file, a system trust store, or a network host. The Adapter under test trusts the test PKI through its in-memory constructor.
1. You MUST generate a scenario from a model (host, names, ALPN lists, byte sequences, slicing, close order), and use the same model as the oracle for what each peer, the tap double, and the test upstream observe. A second implementation MUST NOT serve as the oracle.
1. You MUST give an inbound trait a recording double (here `RecordingTap`) that keeps everything it receives in memory with no limit, and variants that panic on the nth call or never drain, so that a test can show that the Adapter never depends on the domain side.
1. You MUST drive a timeout with `FakeClock::advance` when the Adapter waits through the clock Port, and MUST NOT sleep.
1. You MUST test real sockets only in a separate `tests/loopback.rs`, bound to `127.0.0.1:0` with the port read back from the listener, and MUST NOT use a fixed port. You MUST wrap every await of a loopback test in a `tokio::time::timeout`, so that a hang fails the test and does not stall CI.
1. You MUST check at least one scenario of each integration requirement on real sockets and the same scenario on the in-memory transport, so that a difference between the two is a finding about the double.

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

### Oracle

```rust
// Before: the oracle is a second parser, so a shared misreading passes both.
let expected = other_parser::parse(&wire);
assert_eq!(parser_events(&wire), expected);

// After (crates/mitm-http1/tests/prop_split_invariance.rs): the model that wrote the bytes
// gives the expected events.
let rendered = render(&conv);
let whole = run_steps(&whole_steps(&rendered.client, &rendered.server, false), &BOTH);
let (whole_client, whole_server) = canonical_by_direction(&whole.events);
prop_assert_eq!(&whole_client, &canonical(&rendered.expected_client));
prop_assert_eq!(&whole_server, &canonical(&rendered.expected_server));
```

### Split and interleaving invariance

```rust
// Before: one hand-chosen split stands for every way the network can cut the stream.
parser.push(C2S, &wire[..10], &mut events);
parser.push(C2S, &wire[10..], &mut events);

// After (crates/mitm-http1/tests/prop_split_invariance.rs): generated cuts and order, compared
// per direction after body data is merged.
let split = run_split(&rendered.client, &rendered.server, &client_cuts, &server_cuts, &pick);
let (split_client, split_server) = canonical_by_direction(&split.events);
prop_assert_eq!(&split_client, &whole_client);
prop_assert_eq!(&split_server, &whole_server);
```

### Fuzz target

```rust
// Before: the target only proves that the parser does not panic.
fuzz_target!(|data: &[u8]| {
    let mut parser = Parser::new();
    parser.push(Direction::ClientToServer, data, &mut Vec::new());
});

// After (fuzz/fuzz_targets/http1.rs): the input carries its own split and interleaving
// schedule, and each step asserts an invariant.
parser.push(direction, chunk, &mut events);
assert!(parser.buffered_bytes() <= pushed);
watch.check(&parser, &events);
```

### Kill-point sweep

```rust
// Before: one hand-picked failure stands for every moment a process can die.
fs.fail_on(Op::RenameNoReplace, 1);

// After (crates/mitm-spool/tests/support/crash.rs): freeze after each call count, take the
// image a restart would see, and check it, then restart on it and check again.
for_each_kill_point(&workload, CrashKind::PowerLoss, |n, outcome, image| {
    check_ready_area(&image, Path::new(SPOOL)).expect("complete files only");
    let again = restart(image, outcome, &workload);
    check_ready_area(&again.fs, Path::new(SPOOL)).expect("still complete after recovery");
});
```

## What This Prevents

- **Slow or flaky tests** from real disks, sockets, and sleeps.
- **Untested failure paths**, the ones that leave partial state behind.
- **Silent side effects** that a returned value does not show.
- **Doubles that drift** from the real Adapter.
- **Properties that pass vacuously** because a filter discards most inputs.
- **A shared misreading** between a parser and a second parser used as its oracle.
- **Fuzz findings that are lost**, because a crash input is not turned into a named regression seed.
- **A noisy corpus** of unnamed libFuzzer files in every commit.

## Related Documents

- [Hexagonal Ports and Adapters](./hexagonal-ports-and-adapters.md)
- [Dependency Policy](./dependency-policy.md)
- [Code Review Standards](./code-review-standards.md)
- [Error Handling Standards](./error-handling-standards.md)
