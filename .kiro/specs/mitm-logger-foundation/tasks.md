# Implementation Plan: MITM Logger Foundation

## ⚠️ MANDATORY - READ BEFORE EVERY TASK ⚠️

**YOU MUST FOLLOW THESE RULES FOR EVERY TASK:**

1. **Shell Commands**: Use the session's shell tools on Linux with zsh, as `.kiro/steering/project/spec-execution.md` ("Task Generation Overrides") and `.kiro/steering/local/shell-command-compatibility.md` direct. Do not use `controlPwshProcess` or `executePwsh`. Begin every command with a single leading space, and write scratch files to `tmp/<task-slug>/`.
2. **Gap Analysis**: Perform TWO gap analysis passes BEFORE marking any task complete.
3. **Show Your Work**: Gap analysis must be visible in your response.

If you skip any of these, you have violated the protocol.

---

## Overview

This plan builds the foundation of MITM Logger: the Cargo workspace and its crate layout, the dependency policy and the `xtask` checks that enforce it, the three Ports and their in-memory doubles, the two small Adapters (filesystem and clock), the CA_Provider (`mitm-ca`), the `mitm-logger` binary with its configuration, logging, shutdown handling and CA commands, CI and release workflows, and the steering documents of Requirement 6. It delivers no proxying.

Source documents: `requirements.md` and `design.md` in this directory. Requirement and property numbers below refer to them.

## Development Principles

**IMPORTANT**: Follow these principles strictly during implementation:

1. **Build ugly and working before making it clean**
   - Get it working first
   - Refactor later if needed
   - Don't optimize prematurely

2. **If something isn't specified, ask - don't invent**
   - No assumptions
   - No "improvements"
   - No "I noticed we could also..."

3. **Build exactly what's specified. Nothing more.**
   - No extra features
   - No extra abstractions
   - No extra config options

4. **Stop and ask if stuck for 10+ minutes**
   - Don't waste time debugging hallucinated APIs
   - Use Context7 to check library docs
   - Ask for clarification on ambiguous requirements

5. **Tests named by the design or the Verification requirement are required**
   - Each correctness property of `design.md` is a required task with no `*`
   - This overrides the generic template line "property tests are optional for MVP", as `spec-execution.md` states
   - A task is optional (`*`) only when it adds tests beyond the design's properties and Requirement 7

6. **Follow the Rust steering rules**
   - Hand-written error enums, no `unwrap()` outside tests, 4-space indentation, trailing commas
   - Derive `Debug`, `Clone`, and `PartialEq` on data types where they hold

## Non-Requirements (What NOT to Build)

To maintain simplicity and focus, this implementation explicitly **DOES NOT** include:

❌ Any listener, TLS interception, or proxying (relay spec)
❌ Leaf certificate issuance and the certificate retrieval endpoint (relay spec)
❌ Record types, the YAML schema, or the Spool_Writer (spool spec)
❌ Any parser logic in the Wire_Crates (wire specs)
❌ Settings for the spool path or listen addresses (added by the spool and relay specs under Requirement 5 criterion 2)
❌ HTTP/3, SOCKS, upstream proxies, client certificates, TLS fingerprint mirroring (Requirement 8)
❌ Any Denied_Crate anywhere in the dependency graph, including dev-dependencies
❌ Publishing to a crate registry
❌ Windows support
❌ Environment-variable configuration

**System Characteristics:**

✅ One Cargo workspace with shared edition, MSRV, and dependency table
✅ Port traits in `mitm-ports`, with in-memory doubles in `mitm-testkit`
✅ `cargo xtask check` and `cargo deny check bans` enforcing architecture and dependency policy _(Withdrawn by A1: `cargo deny` is removed; dependency policy is steering and review.)_
✅ `mitm-logger ca init`, `ca export`, `ca fingerprint`, and `run` (CA load and signal wait only)
✅ Flag over Config_File over default settings, with validation
✅ Structured logging that never prints secrets
✅ CI on four targets and tag-triggered release builds
✅ Steering documents for development and testing conventions

## Context7 MCP Usage (CRITICAL)

**Before writing ANY code that uses a library, query Context7 for current documentation.**

**Required libraries to query Context7 for:**

- `tokio` - `io-util`, `sync`, `rt`, `macros`, `signal`, `fs`, `time` features, and `tokio::signal::unix`
- `tokio-util` - `CancellationToken`
- `clap` - derive API, global flags, subcommands, `ValueEnum`
- `serde` and `toml` - derive, `deny_unknown_fields`, error messages with key names
- `tracing` and `tracing-subscriber` - fmt layer, JSON format, custom writers for tests
- `rcgen` - CA certificate parameters, key usages, validity, `KeyPair`, PKCS#8 PEM
- `x509-parser` - parsing a certificate, validity, subject public key info
- `pem` - encode and parse
- `sha2` - SHA-256 digest
- `time` - `OffsetDateTime` arithmetic for certificate validity
- `proptest` - strategies, `ProptestConfig`, async tests
- `tempfile` - temporary directories
- `cargo-deny` - `[bans]` and `[graph]` configuration _(Withdrawn by A1.)_
- `cargo_metadata` or `serde_json` - reading `cargo metadata` output for `xtask`

**Example Context7 queries:**

- "rcgen CertificateParams is_ca key_usages not_before not_after"
- "clap derive global argument subcommand ValueEnum"
- "tokio signal unix SignalKind terminate interrupt"
- "cargo-deny bans deny crate exclude-dev" _(Withdrawn by A1.)_

**Don't assume you know the API. Don't use outdated patterns. Check Context7 first.**

---

## Tasks

- [x] 1. Create the workspace skeleton and policy files
  - [x] 1.1 Create the root `Cargo.toml` and tool configuration
    - Workspace members: the binary, every crate in the design's layout, and `xtask`
    - `[workspace.package]` with edition 2024, `rust-version = "1.85"`, and `publish = false`
    - `[workspace.dependencies]` with the shared version table
    - `.cargo/config.toml` with the alias `xtask = "run --package xtask --"`
    - `rustfmt.toml` with `edition = "2024"`
    - Confirm `target/` and `tmp/` are ignored by `.gitignore`
    - _Requirements: 1.2, 1.11, 1.12, 1.13_
  - [x] 1.2 Create the empty library crates
    - `mitm-ports`, `mitm-record`, `mitm-testkit`, `mitm-http1`, `mitm-http2`, `mitm-ws`, `mitm-sse`, `mitm-capture`, `mitm-spool`, `mitm-policy`, `mitm-ca`, `mitm-fs`, `mitm-clock`, `mitm-intercept` under `crates/`
    - Every manifest inherits edition, `rust-version`, `publish`, and dependency versions from the root, and uses `path` dependencies for first-party crates
    - The four Wire_Crates and `mitm-record` start with `#![forbid(unsafe_code)]` in `lib.rs`
    - _Requirements: 1.1, 1.2, 1.3, 1.12, 1.13, 1.16_
  - [x] 1.3 Create `deny.toml` and `policy/allowed-deps.toml` _(Withdrawn by A1.1: both files deleted.)_
    - `deny.toml` bans every Denied_Crate of the glossary, never sets `exclude-dev`, and sets `all-features = true`
    - `policy/allowed-deps.toml` has an entry for every crate, as the design lists them
    - Run `cargo deny check bans` and confirm it passes
    - _Requirements: 2.1, 2.2, 2.3, 2.5, 2.7_

- [x] 2. Define the Ports and the in-memory doubles
  - [x] 2.1 Implement the Port traits in `mitm-ports`
    - `Clock` with `now`, `monotonic`, and `sleep`
    - `FileKind`, `FileMeta`, `WritableFile`, and `FileSystem`
    - `TransportListener` and `ProxyTransport`
    - Enable only the `io-util`, `sync`, `rt`, and `macros` tokio features
    - _Requirements: 1.5, 1.17_
  - [x] 2.2 Implement `MemFs` in `mitm-testkit`
    - In-memory files and directories with Unix modes
    - `create_new` fails with `AlreadyExists` on an existing path, and `link_no_replace` does the same
    - `fail_on(op, nth)` failure injection and a call log that records operation order
    - _Requirements: 1.7, 3.2, 3.9_
  - [x] 2.3 Implement `FakeClock` and `MemTransport` in `mitm-testkit`
    - `FakeClock` has `advance`, which moves the wall and monotonic readings and wakes due sleepers, and `set_wall`, which moves only the wall reading
    - `MemTransport` provides in-memory duplex streams keyed by address
    - _Requirements: 1.7, 1.17_
  - [x] 2.4 Write example tests for the doubles
    - `set_wall` backward leaves `monotonic` non-decreasing
    - `sleep` completes only after `advance` reaches its deadline
    - `MemFs` failure injection fires on exactly the nth call, and `link_no_replace` refuses to replace
    - `MemTransport` connects and echoes bytes
    - _Requirements: 1.7, 1.17_

- [x] 3. Implement the filesystem and clock Adapters
  - [x] 3.1 Implement `mitm-fs`
    - `FileSystem` over `tokio::fs` and `std::os::unix` modes
    - `link_no_replace` uses `std::fs::hard_link`, and `sync_dir` opens the directory and calls `sync_all`
    - _Requirements: 1.5, 3.2_
  - [x] 3.2 Implement `mitm-clock`
    - `Clock` with `SystemTime::now`, `tokio::time::sleep`, and an `Instant` captured at construction for `monotonic`
    - This is the only crate that calls `Instant::now`
    - _Requirements: 1.5, 1.17_
  - [x] 3.3 Write example tests for the Adapters
    - `mitm-fs` against a `tempfile` directory: modes, exclusive create, `link_no_replace` conflict, `sync_dir`
    - `mitm-clock`: `monotonic` never decreases across calls, and `sleep` waits at least the requested time
    - _Requirements: 1.5, 3.2, 1.17_

- [x] 4. Implement `xtask` checks
  - [x] 4.1 Create `xtask` with the `cargo xtask check` entry point
    - Load `cargo metadata` and the allow list _(Allow list withdrawn by A1.2; only `cargo metadata` is loaded.)_
    - Print each violation with the file and the rule, and exit non-zero when any rule fails
    - _Requirements: 1.1, 1.2, 1.12, 1.13, 1.14_
  - [x] 4.2 Implement the manifest and graph checks
    - Expected crates exist, inherit edition, `rust-version`, `publish`, and dependency versions
    - Every internal dependency is a `path` dependency
    - No crate name equals a third-party crate or `core`, `alloc`, `std`, `test`, `proc_macro`
    - No Domain_Core crate depends, directly or transitively, on an Adapter or on the binary
    - `mitm-record` depends only on `bytes`, and `mitm-spool` and `mitm-capture` have no edge between them
    - Wire_Crates contain `#![forbid(unsafe_code)]`
    - _Requirements: 1.1, 1.2, 1.3, 1.6, 1.12, 1.13, 1.14, 1.16_
  - [x] 4.3 Implement `check_allow_list` as a pure function _(Withdrawn by A1.2: removed from `xtask`.)_
    - `check_allow_list(manifests: &[CrateDeps], allow: &AllowList) -> Vec<Violation>`
    - Covers normal, build, and dev dependencies
    - _Requirements: 2.3, 2.4, 2.5_
  - [x] 4.4 Write property test for the allow list checker _(Withdrawn by A1.2: the test and Property 1 are removed.)_
    - **Property 1: Allow list checker reports exactly the unlisted dependencies**
    - **Validates: Requirements 2.4**
  - [x] 4.5 Implement the source scan, the deny consistency check, and the gitignore check _(deny consistency check withdrawn by A1.2)_
    - Domain_Core sources contain none of `std::fs`, `tokio::fs`, `tokio::net`, `SystemTime::now`, `Instant::now`, `tokio::time`, `std::thread::sleep` outside `#[cfg(test)]`
    - `Instant::now` appears only in `mitm-clock` across the Workspace
    - `deny.toml` bans every crate on the Denied_Crate line of `glossary.md` _(Withdrawn by A1.2: the deny consistency check is removed.)_
    - `git check-ignore` confirms `target/` and `tmp/`
    - _Requirements: 1.5, 1.11, 1.17, 2.2_
  - [x] 4.6 Write example tests for the `xtask` checks
    - Each check passes on the real Workspace and fails on a small fixture that violates its rule
    - _Requirements: 1.5, 1.6, 1.14, 2.2_

- [x] 5. Checkpoint - workspace and policy
  - Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo deny check bans`, and `cargo xtask check`. Ensure all pass, and ask the user if questions arise. _(`cargo deny check bans` withdrawn by A1.)_

- [x] 6. Implement the CA_Provider in `mitm-ca`
  - [x] 6.1 Define the types and errors
    - `CaPaths`, `CaFingerprint` (SHA-256, `Display` as 64 lowercase hex, parse from hex), `CaKey` (`Debug` prints `CaKey(<redacted>)`, no `Display`), `LoadedCa`, and `CaError` with `Display` and `std::error::Error`
    - Every `CaError` message names the CA path and the cause
    - _Requirements: 3.4, 3.5, 4.1_
  - [x] 6.2 Write property test for fingerprint rendering
    - **Property 7: Fingerprint rendering is canonical**
    - **Validates: Requirements 4.1**
  - [x] 6.3 Implement key and certificate generation
    - ECDSA P-256 key, self-signed CA certificate with `CA:TRUE`, `keyCertSign` and `cRLSign`, random serial
    - `not_before` is the clock reading, `not_after` is ten calendar years later with 29 February clamped to 28 February
    - _Requirements: 3.1_
  - [x] 6.4 Implement `init_ca`
    - Refuse when either final file exists, without touching anything
    - Create the directory with mode 0700, create temporary files with `create_new` (key 0600, certificate 0644), write and `sync_all` both
    - `link_no_replace` the key first and the certificate second, `sync_dir`, then remove the temporary files
    - On any failure, remove the temporary files and any final file this call linked, and return an error naming the CA path
    - _Requirements: 3.1, 3.2, 3.8, 3.9_
  - [x] 6.5 Implement `load_ca`
    - Check order: existence, key kind and mode, read and parse, key and certificate match, validity at the clock reading
    - Call no mutating Port method
    - The `Missing` error names `mitm-logger ca init`
    - _Requirements: 3.3, 3.4, 3.5, 3.7_
  - [x] 6.6 Implement `export_pem` and `export_der`
    - PEM is rendered from the certificate DER, and neither function can reach key bytes
    - _Requirements: 4.2, 4.3_
  - [x] 6.7 Write property test for generated CAs
    - **Property 2: A generated CA is a valid, persisted, self-consistent CA**
    - **Validates: Requirements 3.1**
  - [x] 6.8 Write property test for loading
    - **Property 3: Loading a CA preserves files and fingerprint**
    - **Validates: Requirements 3.3**
  - [x] 6.9 Write property test for unusable CA states
    - **Property 4: Unusable CA states are rejected without modification**
    - **Validates: Requirements 3.4**
  - [x] 6.10 Write property test for key permissions
    - **Property 5: Group and other permission bits on the key are rejected**
    - **Validates: Requirements 3.5**
  - [x] 6.11 Write property test for init failures
    - **Property 6: A failed init leaves no partial CA**
    - **Validates: Requirements 3.9**
  - [x] 6.12 Write property test for PEM export
    - **Property 8: PEM export round-trips and carries no key material**
    - **Validates: Requirements 4.2**
  - [x] 6.13 Write example tests for `mitm-ca`
    - Modes and call order of `init_ca` on `MemFs` (key linked before certificate), refusal when one file exists, `export_der` equals the certificate DER, and `load_ca` never creates files when both are absent
    - _Requirements: 3.2, 3.7, 3.8, 4.3, 4.5_

- [x] 7. Checkpoint - CA_Provider
  - Run the full CI command set of task 5. Ensure all pass, and ask the user if questions arise.

- [x] 8. Implement the `mitm-logger` binary
  - [x] 8.1 Implement the `config` module
    - `ConfigFile` (serde, `deny_unknown_fields`), `Overrides`, `Settings`, `LogLevel`, `LogFormat`
    - Default Config_File path and default CA path under `$XDG_CONFIG_HOME/mitm-logger` or `$HOME/.config/mitm-logger`
    - `resolve(flag, file, default)` and `Settings::validate` returning `SettingError { setting, value, reason }`
    - A missing file at the default path means no file, and a missing file named by `--config` is an error
    - _Requirements: 3.6, 5.1, 5.2, 5.3_
  - [x] 8.2 Write property test for precedence
    - **Property 9: Settings precedence is flag, then file, then default**
    - **Validates: Requirements 5.1**
  - [x] 8.3 Write property test for invalid settings
    - **Property 10: Invalid settings are rejected with the setting and value named**
    - **Validates: Requirements 5.3**
  - [x] 8.4 Implement the `logging` module
    - `tracing-subscriber` to standard error, text or JSON, UTC RFC 3339 timestamp, level, named fields
    - `Secret<T>` whose `Debug` and `Display` write `[REDACTED]`
    - A capture writer for tests
    - _Requirements: 5.5_
  - [x] 8.5 Write property test for log secrecy
    - **Property 11: Secret values never reach log output**
    - **Validates: Requirements 5.5**
  - [x] 8.6 Implement the `cli` module
    - `clap` derive structs: global `--config`, `--ca-path`, `--log-level`, `--log-format`, and the subcommands `run`, `ca init`, `ca export [--format pem|der] [<output-file>]`, `ca fingerprint`
    - A bare `mitm-logger` behaves as `run`, and every flag and subcommand has doc comments for `--help`
    - _Requirements: 4.2, 4.3, 4.4, 5.6, 8.1, 8.2, 8.3, 8.4, 8.5_
  - [x] 8.7 Implement the `shutdown` module
    - A `SignalSource` trait, an ordered async hook registry, and a `CancellationToken`
    - The first SIGINT or SIGTERM runs the hooks and returns status 0, and a second signal during the hooks drops them, logs one `warn` entry, and exits with status 130
    - _Requirements: 5.4, 5.7_
  - [x] 8.8 Write example tests for `shutdown`
    - A channel signal source with a hook that never completes: the second signal yields exit status 130 without waiting
    - A normal hook list completes and yields status 0
    - _Requirements: 5.4, 5.7_
  - [x] 8.9 Implement the `commands` module
    - `ca_init` prints the fingerprint to standard output, `ca_fingerprint` and `ca_export` call `load_ca` and write nothing on error
    - `ca_export` creates the output file only after `load_ca` succeeds, and overwrites an existing output file
    - `run` validates settings, initializes logging, loads the CA, logs `ca loaded` with the fingerprint and path, then waits for shutdown
    - Exit statuses: 0, 1 for CA and runtime errors, 2 for invalid settings or usage
    - _Requirements: 3.1, 3.4, 3.7, 4.1, 4.2, 4.3, 4.4, 4.5, 5.3, 5.4_
  - [x] 8.10 Wire the composition root in `main`
    - Build `mitm-fs` and `mitm-clock`, call the command, and map the result to an exit status
    - The binary is the only crate that constructs Adapters
    - _Requirements: 1.4, 1.6_

- [x] 9. Write the binary integration tests
  - [x] 9.1 CA command tests against a temporary CA path
    - `ca init` creates `ca-key.pem` (0600) and `ca-cert.pem` (0644) in a 0700 directory, prints the fingerprint, and the fingerprint equals the SHA-256 of the certificate DER
    - `ca fingerprint` and `ca export` (PEM, DER, file, standard output) output matches, and the export contains no private key
    - Failures: no CA, one file only, key with mode 0644, and `ca init` with an existing CA each exit 1, name the path, leave files unchanged, and print nothing to standard output
    - A failed init leaves no temporary file
    - _Requirements: 3.1, 3.2, 3.4, 3.5, 3.8, 3.9, 4.1, 4.2, 4.3, 4.4, 4.5, 7.1_
  - [x] 9.2 Configuration tests
    - A flag overrides the same Config_File setting
    - An invalid Config_File value, an unknown key, and a missing explicit `--config` each exit 2 and name the setting and value, and `run` never reaches the CA load
    - _Requirements: 5.1, 5.3, 7.2_
  - [x] 9.3 Run and signal tests
    - `run` with a valid CA logs `ca loaded` with the fingerprint, then exits 0 on SIGTERM and on SIGINT in separate runs
    - `run` with no CA exits 1 and names `mitm-logger ca init`
    - _Requirements: 3.4, 5.4_
  - [x] 9.4 Help and non-goal tests
    - `--help` and each subcommand's `--help` exit 0 and describe every flag
    - No flag or Config_File key exists for SOCKS, an upstream proxy, client certificates, or fingerprint mirroring
    - _Requirements: 5.6, 8.1, 8.2, 8.3, 8.4, 8.5_

- [x] 10. Checkpoint - binary
  - Run the full CI command set of task 5. Ensure all pass, and ask the user if questions arise.

- [x] 11. Add CI and release workflows
  - [x] 11.1 Create `.github/workflows/ci.yml`
    - Matrix: Linux x86_64, Linux aarch64, macOS x86_64, macOS aarch64
    - Steps: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo build --workspace`, `cargo test --workspace`, `cargo deny check bans`, `cargo xtask check` _(`cargo deny check bans` withdrawn by A1.1.)_
    - A release build of `mitm-logger` followed by a link check (`ldd` on Linux, `otool -L` on macOS) that fails on any library outside the operating system's C runtime and system libraries
    - _Requirements: 1.8, 1.9, 1.10, 7.3_
  - [x] 11.2 Create `.github/workflows/release.yml`
    - Trigger on a version tag, build the release binary on each of the four targets, and attach the executables to the GitHub release
    - No `cargo publish` step
    - _Requirements: 1.8, 1.15_
  - [x] 11.3 Run the link check locally on the release binary
    - Confirm the release build starts with `mitm-logger --help` and links no unexpected shared library
    - _Requirements: 1.9_

- [x] 12. Write and review the steering documents
  - [x] 12.1 Write the general Development_Steering and Testing_Steering under `practices/`
    - Hexagonal Ports and Adapters in a Rust workspace
    - Dependency policy with `cargo-deny` and allow lists _(`cargo-deny` and allow list parts withdrawn by A1.3; the document is now allow/deny steering.)_
    - Workspace crate naming and publishing
    - Testing with in-memory Port doubles and failure injection, including `proptest` conventions
    - Each document has a core principle, enforceable rules, and before-and-after examples taken from this repository's code
    - Check the existing documents first, and neither duplicate nor contradict them
    - _Requirements: 6.1, 6.2, 6.6, 6.7, 6.9_
  - [x] 12.2 Write the MITM Logger Steering_Documents under `project/`
    - The crate map and the Denied_Crate list
    - CA and configuration conventions: CA file layout, flag over file over default, exit statuses
    - The glossary already holds all terms, so add none here
    - _Requirements: 6.1, 6.2, 6.6, 6.7, 6.9_
  - [x] 12.3 Review the steering against the finished code
    - Confirm each document matches the code as built, and correct any wrong or missing rule before this task is marked complete
    - _Requirements: 6.3, 6.4, 6.5, 6.8_

- [x] 13. Final verification and spec bookkeeping
  - [x] 13.1 Run the full verification
    - `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo build --workspace`, `cargo test --workspace`, `cargo deny check bans`, and `cargo xtask check` all pass _(`cargo deny check bans` withdrawn by A1.)_
    - Re-read Requirement 7 and confirm each of its criteria names a test that exists
    - _Requirements: 7.1, 7.2, 7.3_
  - [x] 13.2 Update the spec-execution steering
    - Set the foundation line in Current State to show design.md and tasks.md complete, update the "Last updated" date, and sync `design.md` to the code as built, without editing `requirements.md`
    - _Requirements: 6.8_

- [x] 14. Final checkpoint
  - Ensure every test passes, and ask the user if questions arise.

## Amendments

- [x] A1. Remove `cargo-deny` and the dependency allow list
  - [x] A1.1 Delete `deny.toml` and `policy/allowed-deps.toml`, and remove the `cargo-deny` install and `cargo deny check bans` steps from `.github/workflows/ci.yml`
    - _Amends Requirement 2 criteria 2, 4, and 7 (withdrawn)_
  - [x] A1.2 Remove the allow list and deny-consistency checks from `xtask` (`allow.rs`, `allow_check.rs`, `allow_check_props.rs`, the deny and glossary comparison in `policy.rs`, and the `Context` allow list), keeping layering, source scan, manifest, and gitignore checks; update its tests and docs comments
    - _Amends Requirement 2 criteria 2 and 4 (withdrawn)_
  - [x] A1.3 Rewrite `practices/code-quality/dependency-policy.md` as steering for what to allow and what to deny (Denied_Crate list, permitted purposes of Requirement 2 criterion 3, review expectations), and remove allow-list and `cargo deny` references from `project/crate-map.md`, the glossary, and `design.md`
    - _Amends Requirement 2 criteria 1, 3, and 6 (now upheld by steering and review)_
  - [x] A1.4 Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo xtask check`

- [x] A2. Keep `README.md` current
  - [x] A2.1 Add `.kiro/steering/project/readme-upkeep.md` (principle, rules, before and after examples) requiring every task that changes user-visible behavior, commands, flags, settings, files, build or test steps, or spec status to update `README.md` before it is marked complete, and add the same rule to the task rules in `.kiro/steering/project/spec-execution.md`
    - _Requirements: 6.10_
  - [x] A2.2 Write `README.md` as built so far: purpose and scope, spec status table, supported targets, build and test, `mitm-logger` commands and flags, Config_File and settings, CA layout and trust steps, exit statuses, Workspace layout, and dependency and development rules; status badges are allowed, no image is needed
    - Every command, flag, path, and status value must be checked against the code
    - _Requirements: 6.10, 6.11_
  - [x] A2.3 Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo xtask check`, and check the README examples by running them

- [x] A3. Trunk-based development and pull requests
  - [x] A3.1 Add `.kiro/steering/practices/workflows/trunk-based-development.md` (principle, rules, before and after examples): short-lived branches from `main` with a naming scheme, no direct pushes to `main`, one pull request per task or small group of tasks, conventional commit pull request titles, squash merge, CI green before merge, the README and steering and spec-status checklist in every pull request, pull requests opened with `gh` only after the user agrees, and the repository settings the user applies by hand (branch protection, required checks, squash only); link it from `spec-execution.md`
    - _Requirements: 6.12_
  - [x] A3.2 Add `.github/pull_request_template.md` with that checklist, make `ci.yml` run on pull requests and on pushes to `main` only, and note in `README.md` that the macOS trust steps are untested and that no Docker image is provided yet
    - _Requirements: 6.10, 6.12_
  - [x] A3.3 Prove the workflow: create a branch with these changes, push it, open a pull request with `gh`, and confirm the CI checks run on it; report the result and the settings the user must apply

- [x] A4. Spec work always goes through a pull request; other changes may go to `main`
  - [x] A4.1 Update `trunk-based-development.md`, the PR template, and the README Contributing section for Requirement 6 criterion 13: spec work always through a pull request, other small changes may be pushed directly when the maintainer chooses, branch protection optional, auto-merge enabled in the repository but agents merge or enable auto-merge only when the user asks
    - _Requirements: 6.12, 6.13_
  - [x] A4.2 Sync the foundation `design.md` steering table and coverage table, and check the README and `spec-execution.md` for statements that contradict criterion 13

- [x] A5. Raise the minimum supported Rust version to the current stable release
  - [x] A5.1 Set `rust-version = "1.100"` in the root `Cargo.toml` and `fuzz/Cargo.toml`, and update the README, the foundation `design.md`, and `workspace-crates.md`; confirm build, clippy, tests, and `cargo xtask check` pass; collapse the `if` chains that the newer clippy flags into let chains, replace `chunks_exact(2)` with `as_chunks`, and remove the workspace entries and manifest dependencies that no code uses yet, because the stable cargo's unused dependency lints apply at this version and fail `clippy -D warnings`
    - Reason: stable is Rust 1.100.1 and CI installs it; the spool design uses `std::fs::File::try_lock` (stable since Rust 1.89), and there is no need to hold the older minimum
    - _Requirements: 1.2_

- [x] A6. Port additions and host types for the spool
  - Executed by tasks 1 and 2 of the spool tasks.md
  - Add `target.rs` (`NormalizedHost`, `HostError`, `is_plain_dns_name`) to `mitm-ports`; add `create_dir`, `rename_no_replace`, `read_dir`, `try_lock_exclusive`, the `Lock` type, and `FileMeta::dev` to the `FileSystem` Port; implement them in `mitm-fs` (`File::try_lock`, and `libc` for no-replace rename with `unsafe` confined to one Adapter module); add them, `freeze_after`, `crash_image`, `on_call`, device ids, `lock_held_elsewhere`, and `entries` to `MemFs`, with tests
  - The spool spec states the need; this task is checked when spool task 4 passes
  - _Amends Requirement 1 criteria 5, 7, and 16 (additive: no criterion changes)_

- [x] A7. Let `mitm-record` depend on `mitm-ports`
  - Executed by task 3.1 of the spool tasks.md
  - Add `mitm-ports` to the dependencies of `mitm-record`, and change `RECORD_ALLOWED_DEPS` in `xtask/src/graph.rs`, its fixtures, and its tests in the same change
  - Requirement 1 criterion 16 already permits the Ports crate dependency; the `xtask` check was stricter than the requirement
  - This task is checked when spool task 4 passes
  - _Amends Requirement 1 criterion 16 (implementation of the existing text)_

- [ ] A8. Spool settings and SIGHUP
  - Executed by tasks 13.1 and 13.2 of the spool tasks.md
  - Add the nine `[spool]` settings, their flags, and their validation to the Config_File and the command line, register the spool's Graceful_Shutdown hook, and handle SIGHUP for journal rotation
  - Requirement 5 criterion 2 requires each spec to add its settings; SIGHUP is not a shutdown signal, so Requirement 5 criterion 4 is unchanged
  - This task is checked when spool task 15.6 is checked
  - _Amends Requirement 5 criteria 1, 2, and 3 (additive)_

- [x] A9. Keep concept documents in `docs/`
  - [x] A9.1 Add `.kiro/steering/project/docs-upkeep.md` (principle, rules, what counts as a change, before and after examples) and link it from `spec-execution.md`, `readme-upkeep.md`, and the README; add the docs step to "Task Generation Overrides" of `spec-execution.md` and a docs line to its "This File Must Evolve" list
    - _Requirements: 6.14_
  - [x] A9.2 Write `docs/README.md` (index and reading order), `architecture.md`, `interception.md`, `spooling.md`, `record-format.md`, `configuration.md`, `certificate-authority.md`, `wire-parsing.md`, and `development.md`, each opening with a status block (Built, Designed not built, Planned) that names the spec, and add a Documentation section to `README.md`
    - _Requirements: 6.14_
  - [x] A9.3 Verify the documents against the code: run every command and example of the built documents, check each flag against `mitm-logger --help`, run the `mitm-http1` examples with a scratch program, run the `http1` fuzz target for a short time, check every relative link, and run `get_diagnostics` on every Markdown file
    - Reason: `docs-upkeep.md` rules 5 and 6 apply to the first documents too
    - _Requirements: 6.14_

## Notes

- Tasks within one wave of the dependency graph below do not depend on each other. Execute waves in order.
- `xtask` (task 4) and the Adapters (task 3) depend only on the Ports and the workspace, so they can run beside each other.
- Checkpoints 5, 7, 10, and 14 are leaf tasks that run the CI command set. They never edit code except to fix a failure they report.

## Task Dependency Graph

```json
{
  "waves": [
    { "id": 0, "tasks": ["1.1"] },
    { "id": 1, "tasks": ["1.2", "1.3"] },
    { "id": 2, "tasks": ["2.1"] },
    { "id": 3, "tasks": ["2.2", "2.3", "3.1", "3.2", "4.1"] },
    { "id": 4, "tasks": ["2.4", "3.3", "4.2", "4.3"] },
    { "id": 5, "tasks": ["4.4", "4.5"] },
    { "id": 6, "tasks": ["4.6", "5"] },
    { "id": 7, "tasks": ["6.1"] },
    { "id": 8, "tasks": ["6.2", "6.3"] },
    { "id": 9, "tasks": ["6.4", "6.5", "6.6"] },
    { "id": 10, "tasks": ["6.7", "6.8", "6.9", "6.10", "6.11", "6.12", "6.13"] },
    { "id": 11, "tasks": ["7", "8.1", "8.4", "8.7"] },
    { "id": 12, "tasks": ["8.2", "8.3", "8.5", "8.6", "8.8"] },
    { "id": 13, "tasks": ["8.9"] },
    { "id": 14, "tasks": ["8.10"] },
    { "id": 15, "tasks": ["9.1", "9.2", "9.3", "9.4", "11.1", "11.2"] },
    { "id": 16, "tasks": ["10", "11.3"] },
    { "id": 17, "tasks": ["12.1", "12.2"] },
    { "id": 18, "tasks": ["12.3"] },
    { "id": 19, "tasks": ["13.1", "13.2"] },
    { "id": 20, "tasks": ["14"] },
    { "id": 21, "tasks": ["A6. Port additions and host types for the spool"] },
    { "id": 22, "tasks": ["A7. Let `mitm-record` depend on `mitm-ports`"] },
    { "id": 23, "tasks": ["A8. Spool settings and SIGHUP"] }
  ]
}
```
