# Development

| Part | State | Delivered by |
|---|---|---|
| Build, test, lint, and `cargo xtask check` | Built | [foundation](../.kiro/specs/mitm-logger-foundation/design.md) |
| CI on four targets and the `http1` fuzz job | Built | foundation and wire-http1 |
| Trunk-based workflow and pull request template | Built | foundation (amendments A3 and A4) |
| Fuzz targets for `mitm-http2`, `mitm-ws`, `mitm-sse` | Planned | http2 and ws-sse |
| Spool crash, process, and independent-reader tests (`crates/mitm-spool/tests`, `crates/mitm-logger/tests/spool_crash.rs`, `spool_run.rs`, `spool_settings.rs`) | Built | [spool](../.kiro/specs/mitm-logger-spool/design.md), section "Testing Strategy" |
| Relay integration and loopback tests over `MemTransport` and sockets | Designed, not built | [relay](../.kiro/specs/mitm-logger-relay/design.md), section "Testing Strategy" |

This page says where to find each rule and how to run each check. It does not copy the rules. The README has the commands in short form.

## Workflow

`main` is the trunk and is always releasable. Spec work (the requirements, design, and tasks of a spec, and the code, tests, and documentation its tasks produce) reaches `main` through a squash-merged pull request whose CI checks are green. Work happens on a short-lived branch named `<type>/<slug>` (`feat`, `fix`, `docs`, or `chore`) from an up-to-date `main`, and the pull request title is in conventional commit form because the squash merge uses it as the commit message. The maintainer may push other small changes directly. The full rules, including what an agent may and may not do, are in [trunk-based-development.md](../.kiro/steering/practices/workflows/trunk-based-development.md), and the title format is in [git-commit-standards.md](../.kiro/steering/practices/workflows/git-commit-standards.md).

Every pull request answers the checklist in [pull_request_template.md](../.github/pull_request_template.md): the README and these documents match the code, the steering is updated, the spec status agrees with [spec-execution.md](../.kiro/steering/project/spec-execution.md), task checkboxes are updated, and CI passes.

Work moves through the specs in dependency order, and a change to behavior starts in `requirements.md`, then `design.md`, then `tasks.md`, then code. Read [spec-execution.md](../.kiro/steering/project/spec-execution.md) before you change a spec. Keep [README.md](../README.md) and these documents current as [readme-upkeep.md](../.kiro/steering/project/readme-upkeep.md) and [docs-upkeep.md](../.kiro/steering/project/docs-upkeep.md) require.

## Build and check

Run these from the repository root. CI runs the same set on every runner.

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo build --workspace
cargo test --workspace
cargo xtask check
cargo build --release --package mitm-logger
```

`cargo xtask check` is an alias for the `xtask` crate. It checks crate layering against the [crate map](../.kiro/steering/project/crate-map.md), the dependency policy (no Denied_Crate), a source scan, and manifest and `.gitignore` rules. A scratch build directory keeps the result out of `target/`: set `CARGO_TARGET_DIR=tmp/<slug>/target`.

The Workspace uses Rust edition 2024 with `rust-version = "1.100"`. Every Workspace crate has `publish = false`: MITM_Logger is distributed only as per-target executables attached to GitHub releases.

## Testing layers

| Layer | What it checks | Where |
|---|---|---|
| Unit tests | Specific examples, edge cases, and error conditions | `#[cfg(test)] mod tests` beside the code |
| Property tests (`proptest`) | A rule that holds for all inputs, each named in a doc comment with its requirement | `crates/*/tests/prop_*.rs`, `*_props*.rs` |
| In-memory Port doubles | Domain code on `MemFs`, `FakeClock`, and `MemTransport`, with failure injection, so no test touches the real disk, network, or clock | `mitm-testkit` |
| Adapter tests | An Adapter against its real facility, in its own crate | `mitm-ca`, `mitm-fs`, `mitm-clock` |
| Conformance vectors | The examples of a protocol standard replayed through a parser | `crates/mitm-http1/tests/conformance.rs` |
| Fuzzing | A parser never panics, hangs, or buffers more than it was given | `fuzz/` |

The rules are in [testing-with-port-doubles.md](../.kiro/steering/practices/code-quality/testing-with-port-doubles.md) and [hexagonal-ports-and-adapters.md](../.kiro/steering/practices/code-quality/hexagonal-ports-and-adapters.md). A failing property test records its input in a `*.proptest-regressions` file beside the test, and later runs replay it first. Commit those files.

The spool spec has built its tests: kill-point sweeps over `MemFs` crash images, a crash test that re-executes the test binary and kills the child with SIGKILL (`crates/mitm-logger/tests/spool_crash.rs`), process tests of `run` with SIGHUP and SIGTERM (`spool_run.rs`, including a Journal_Line test that lands a synthetic Batch_File through the test-only hook of `crates/mitm-logger/src/test_hook.rs`, which only the `test-support` feature compiles and only a dev-dependency enables, so release builds do not contain it), and two independent YAML 1.2 readers (`saphyr` and a strict reader in `crates/mitm-spool/tests/support/`). The relay design adds integration tests over `MemTransport` and loopback sockets. Those are designed and not built. See "Testing Strategy" in each design.

## Fuzzing

The fuzz crate `fuzz` is outside the Workspace, so the commands above do not build it. It needs the nightly toolchain and `cargo-fuzz`:

```sh
cargo install cargo-fuzz --locked
cd fuzz
cargo +nightly fuzz run http1 -- -max_total_time=60 -timeout=10
```

The target starts from the seed corpus in `fuzz/corpus/http1`. It fails on a panic, an out-of-memory result, or a hang, and writes the crash input to `fuzz/artifacts/http1/`, which Git ignores. A failure that fuzzing finds becomes a unit test beside the code. A run of 10 seconds with this command completed about 137,000 executions with no failure.

Every Wire_Crate gets its own target under `fuzz/fuzz_targets/`. The fuzz crate may depend only on `libfuzzer-sys` and the Wire_Crates, and `cargo xtask check` does not read it, so a reviewer checks its `Cargo.toml` against [crate-map.md](../.kiro/steering/project/crate-map.md).

## Continuous integration

[ci.yml](../.github/workflows/ci.yml) runs on every pull request that targets `main` and on every push to `main`.

| Job | Steps |
|---|---|
| Four runners: Linux x86_64, Linux aarch64, macOS x86_64, macOS aarch64 | `cargo fmt --check`, `cargo clippy`, `cargo build`, `cargo test`, `cargo xtask check`, a release build, and a link check that the executable loads only the operating system's C runtime and system libraries |
| `Fuzz http1` (Linux, nightly) | `cargo fuzz run http1 -- -max_total_time=60 -timeout=10`, with crash artifacts uploaded |

[release.yml](../.github/workflows/release.yml) builds one executable per target. A release is cut from `main` by pushing a `vMAJOR.MINOR.PATCH` tag, after the version bump has been merged and only when the maintainer asks. See [semantic-versioning-standards.md](../.kiro/steering/practices/workflows/semantic-versioning-standards.md).

## Rules that apply to the code

- **Layering and dependencies.** [crate-map.md](../.kiro/steering/project/crate-map.md) and [dependency-policy.md](../.kiro/steering/practices/code-quality/dependency-policy.md). A new direct dependency needs a purpose the foundation permits.
- **Parsers.** [passive-parser-contract.md](../.kiro/steering/project/passive-parser-contract.md), summarized in [wire-parsing.md](wire-parsing.md).
- **Relay and tap.** [relay-and-tap-contract.md](../.kiro/steering/project/relay-and-tap-contract.md), summarized in [interception.md](interception.md).
- **Spool format.** [spool-format.md](../.kiro/steering/project/spool-format.md), summarized in [record-format.md](record-format.md).
- **CA and configuration.** [ca-and-configuration.md](../.kiro/steering/project/ca-and-configuration.md), summarized in [configuration.md](configuration.md) and [certificate-authority.md](certificate-authority.md).
- **Errors and logging.** [error-handling-standards.md](../.kiro/steering/practices/code-quality/error-handling-standards.md) and [logging-standards.md](../.kiro/steering/practices/code-quality/logging-standards.md). Never log a CA key, a redacted header, or a captured payload.
- **Terms.** [glossary.md](../.kiro/steering/project/glossary.md).
