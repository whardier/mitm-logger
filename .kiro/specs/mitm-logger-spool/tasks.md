# Implementation Plan: MITM Logger Spool

## ⚠ MANDATORY - READ BEFORE EVERY TASK ⚠

**YOU MUST FOLLOW THESE RULES FOR EVERY TASK:**

1. **Shell Commands**: Use the session's shell tools on Linux with zsh, as `.kiro/steering/project/spec-execution.md` ("Task Generation Overrides") and `.kiro/steering/local/shell-command-compatibility.md` direct. Do not use `controlPwshProcess` or `executePwsh`. Begin every command with a single leading space (`.kiro/steering/local/shell-history-suppression.md`), and write scratch files to `tmp/<task-slug>/` (`.kiro/steering/local/prefer-tmp.md`).
2. **Gap Analysis**: Perform TWO gap analysis passes BEFORE marking any task complete.
3. **Show Your Work**: Gap analysis must be visible in your response.

If you skip any of these, you have violated the protocol.

---

## Overview

This plan builds the spool: the Record model (`mitm-record`), the Spool_Writer (`mitm-spool`), and the settings, startup wiring, and signal handling that connect them to the binary. It first lands the foundation amendments that the design lists: the host types in `mitm-ports`, the new `FileSystem` Port methods with their `mitm-fs` and `MemFs` implementations, and the `xtask` change that lets `mitm-record` depend on `mitm-ports`. It then adds the Record types, the first-party YAML emitter and the Element schema, two independent YAML 1.2 test readers, the layout and identifier rules, the writer (compression, journal, batching, landing, spill files, startup recovery, tasks), every correctness property of the design, the example tests, the real-process kill test, the steering review, the README update, and the spec status update.

Source documents: `requirements.md` and `design.md` in this directory. Requirement and property numbers below refer to them. A reference to another spec names it. The design was synced to the code on main before this file was written (foundation as built: Rust 1.100 minimum, the unused-dependency lints, the placeholder `mitm-record` crate with no dependencies, `mitm-ports`, `mitm-fs`, `mitm-clock`, `mitm-testkit` with `MemFs`, `FakeClock`, and `MemTransport`, and the `xtask` checks including `record-dependencies`).

The foundation spec is complete, but this spec amends it (foundation tasks A6, A7, and A8, which this plan executes). The foundation spec therefore stays complete with open amendments until tasks 4 and 15.6 check them. The Current State line of the foundation spec in `spec-execution.md` does not change for that.

Each branch carries one task or a small group of related tasks, starts from an up-to-date `main`, and becomes one pull request (`.kiro/steering/practices/workflows/trunk-based-development.md`). Spec work never goes to `main` by a direct push. The agent opens a pull request only after the user agrees, and never merges it.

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
   - Each correctness property of `design.md` (1 to 20, 22 to 27; property 21 is withdrawn) is a required task with no `*`
   - The example, escape-table, reference-Element, strict-reader, adapter, double, binary, and real-kill tests that the design's Testing Strategy names are required
   - This overrides the generic template line "property tests are optional for MVP", as `spec-execution.md` states
   - A task is optional (`*`) only when it adds tests beyond the design

6. **No dependency before its code**
   - The stable cargo's unused-dependency lints fail `clippy -D warnings` for a dependency that no code uses
   - A dependency is declared in a crate manifest, and in `[workspace.dependencies]`, only in the task whose code uses it, as the task text says
   - Each task that adds a dependency runs `cargo tree` and checks the graph for a Denied_Crate (`.kiro/steering/practices/code-quality/dependency-policy.md`)
   - A module or function that the public API does not reach yet is `pub` inside a `pub mod`, or carries `#[expect(dead_code, reason = "...")]` that the wiring task removes

7. **Follow the Rust steering rules**
   - `.kiro/steering/code-formatting/languages/rust-formatting.md`, `.kiro/steering/project/spool-format.md`, and `.kiro/steering/project/passive-parser-contract.md` for the no-panic lint set
   - `mitm-record` and `mitm-spool` declare `#![forbid(unsafe_code)]` and deny `unwrap_used`, `expect_used`, and `panic` outside test code
   - Offsets, counters, and sizes use `checked_*` or `saturating_*` arithmetic
   - 4-space indentation, trailing commas, and `Debug`, `Clone`, `PartialEq` on data types

8. **Keep the Domain_Core on the Ports**
   - `mitm-record` and `mitm-spool` never name `std::fs`, `std::net`, `std::time::Instant`, `SystemTime::now`, `mitm-fs`, `mitm-clock`, or `tokio::time`
   - Time comes from `Clock::now`, `Clock::monotonic`, and `Clock::sleep`
   - All file and directory work goes through the `FileSystem` Port
   - Only `mitm-fs` contains `unsafe`, in one module, each call with a `// SAFETY:` comment

9. **Failures never reach the relay**
   - `SpoolHandle::append` returns nothing
   - A failed Batch is logged and dropped through the one failure path of the design, with paths, identifiers, counts, and causes in the log and never payload bytes or header values

## Non-Requirements (What NOT to Build)

To maintain simplicity and focus, this implementation explicitly **DOES NOT** include:

❌ Any socket, listener, TLS, or relay code (relay spec)
❌ Building Records from parsed HTTP, WebSocket, or SSE events, content decoding, or header redaction (http-capture, ws-sse, and http2 specs)
❌ The consumer side: no ingest, no acknowledgement, no consumption state, no retention or cleanup of Journal_Files, Batch_Files, or Payload_Files
❌ Any scan of the Ready_Area at startup, and any repair beyond the Landing_Manifest collection and the Tmp_Area sweep
❌ A YAML library outside `[dev-dependencies]`, a YAML 1.1 reader, `ayaml`, `yaml-rust2`, `serde_yaml`, or any libyaml binding
❌ A probe or a fallback for a filesystem that lacks no-replace rename support
❌ `sync_all` of a Journal_File, a `tokio::time` call in the Domain_Core, or a second host type
❌ New exit statuses (the existing 1 and 2 are used)
❌ Abstractions "for future flexibility"

**System Characteristics:**

✅ `NormalizedHost`, `HostError`, and `is_plain_dns_name` defined once in `mitm-ports`
✅ Four new `FileSystem` Port methods and `FileMeta::dev`, implemented by `mitm-fs` and `MemFs`, with the crash-image and call-hook helpers on `MemFs`
✅ Twelve Record kinds in `mitm-record` with identifiers rendered by one function
✅ A first-party YAML emitter that writes only the subset of Requirement 5, read back by `saphyr` and by a strict subset reader
✅ One task per Batch_Key, one journal task, one failure path, and one landing sequence with the flushes of Requirement 10
✅ Startup with an advisory lock, the Landing_Manifest collection, and the Tmp_Area sweep
✅ Every correctness property as a `proptest` test on `MemFs` and `FakeClock`, kill-point and power-loss sweeps, and one real SIGKILL test
✅ Steering, README, and spec status that match the finished code

## Context7 MCP Usage (CRITICAL)

**Before writing ANY code that uses a library, query Context7 for current documentation.**

**Required libraries to query Context7 for:**

- `zstd` (0.14) - `zstd::stream::raw::Encoder`, `Operation::run`, `flush`, and `finish`, `InBuffer` and `OutBuffer`, `zstd_safe::CParameter` (`WindowLog`, `ChecksumFlag`, `CompressionLevel`), `zstd::stream::decode_all`, and the frame header layout (the design notes that Context7 had no entry when it was written, so also read the crate docs and RFC 8878)
- `saphyr` (0.4) and `saphyr-parser` - loading a multi-document string, scalar resolution with the YAML 1.2 core schema, and the node types
- `libc` - `renameat2`, `RENAME_NOREPLACE`, `AT_FDCWD`, `renamex_np`, `RENAME_EXCL`, `EEXIST`, `ENOENT`, `EXDEV`, and which targets provide each
- `tokio` - `spawn`, `sync::mpsc::unbounded_channel`, `sync::oneshot`, `sync::Mutex`, `select!`, `#[tokio::test(flavor = "current_thread")]`, and the `rt`, `sync`, `macros`, and `signal` features (`signal::unix` for SIGHUP)
- `bytes` - `Bytes`, `Bytes::copy_from_slice`, and `BytesMut`
- `proptest` - `proptest!`, `ProptestConfig::with_cases`, `prop_compose!`, `prop_oneof!`, `any::<Vec<u8>>`, `sample::Index`, `prop_assert!`, and regression-file behavior
- `tracing` and `tracing-subscriber` - `tracing::error!` with named fields, `tracing::subscriber::with_default`, `fmt().with_writer`, and `MakeWriter`
- `clap` (derive) - a flag with an explicit boolean value (`--batching false`), `ArgAction::Set`, `value_parser!`, and `global = true`
- `serde` and `toml` - a nested `[spool]` table with `deny_unknown_fields`
- `tempfile` - `tempdir` for the adapter and real-kill tests
- `std::fs::File::try_lock` (stable since Rust 1.89) and `std::os::unix::fs::MetadataExt::dev` - read the standard library docs

**Example Context7 queries:**

- "zstd rust raw Encoder set_parameter WindowLog flush"
- "zstd rust CParameter checksum flag"
- "saphyr Yaml load_from_str multiple documents"
- "libc renameat2 RENAME_NOREPLACE"
- "tokio mpsc unbounded_channel recv select"
- "tracing-subscriber with_default fmt writer"
- "clap derive bool flag explicit value"

**Don't assume you know the API. Don't use outdated patterns. Check Context7 first.**

---

## Tasks

- [x] 1. Host types in `mitm-ports` (foundation amendment A6, part 1)
  - [x] 1.1 Add `crates/mitm-ports/src/target.rs` and re-export it from `lib.rs`
    - Add `bytes.workspace = true` to the `mitm-ports` manifest in this task, because `NormalizedHost` holds `bytes::Bytes`
    - `NormalizedHost` with `new`, `from_normalized`, `from_ip`, `from_socket_addr`, `as_bytes`, `is_empty`, `to_str`, `connect_host`, `is_plain_dns_name`, and `ip_literal`, derives `Debug`, `Clone`, `PartialEq`, `Eq`, `Hash`, `PartialOrd`, `Ord`, and implements `Display` as the bytes through `escape_ascii`
    - `new` applies the four steps of the relay design in order: port rule, bracket rule, one trailing ".", ASCII lowercase; it never fails
    - `pub fn is_plain_dns_name(host: &[u8]) -> bool` and `HostError { Empty }` with hand-written `Display` and `Error`
    - Do not add `Target`: the relay spec adds it to this module
    - Follow "Host and target types" in `.kiro/specs/mitm-logger-relay/design.md` exactly, and check each rule against it
    - _Requirements: 1.6, 1.7, 1.8, 5.12_
  - [x] 1.2 Write the property tests for `NormalizedHost` in `crates/mitm-ports/tests/prop_host.rs`
    - Add `proptest.workspace = true` to the `[dev-dependencies]` of `mitm-ports` in this task
    - For any byte string, `new` returns a host with no ASCII uppercase letter and never panics; for any DNS name, IPv4 literal, or bracketed IPv6 literal and any port, `new` of `host:port` equals `new` of `host`; an IPv6 address text, with or without brackets or a zone, gets its bracketed form; a value with two or more ":" that is not an IPv6 address keeps its bytes
    - `from_normalized(b).as_bytes() == b` for every byte string, and `from_normalized(h.as_bytes()) == h` for every host
    - `from_ip` and `from_socket_addr` bracket exactly the IPv6 addresses, and `ip_literal` returns the address when it has no scope id
    - `is_plain_dns_name` equals an independent label-by-label check of the glossary rule, is false for the empty host and every bracketed IPv6 literal, and is true for every IPv4 dotted-decimal literal
    - Tag: **Feature: mitm-logger-relay, Property 3 (NormalizedHost part): Authorities round-trip and normalize**, 256 cases; the relay spec adds the authority and `Target` parts to its own tests
    - Supports spool Properties 2 and 20, which rely on `NormalizedHost` holding arbitrary bytes
    - **Validates: Requirements 1.6, 1.7, 1.8, 5.12**

- [x] 2. Port additions, the `mitm-fs` Adapter, and the `MemFs` double (foundation amendment A6, part 2)
  - [x] 2.1 Extend the Port traits in `crates/mitm-ports/src/lib.rs`
    - `FileMeta` gains `dev: u64`; add `DirEntry { name: OsString, kind: FileKind }`
    - `FileSystem` gains `type Lock: Send + 'static` and `create_dir`, `rename_no_replace`, `read_dir`, and `try_lock_exclusive`, with the error contracts of the design's "Port additions" and doc comments that state them
    - Fix every existing implementor and every constructor of `FileMeta` that this breaks, so the workspace builds, using the minimal stub that returns `ErrorKind::Unsupported` where task 2.2 or 2.3 supplies the real code
    - _Requirements: 2.2, 2.11, 2.12, 2.15_
  - [x] 2.2 Implement the four methods and `FileMeta::dev` in `mitm-fs`
    - `create_dir`: one level, `AlreadyExists` for any existing path, `NotFound` for a missing parent, mode set explicitly after creation so the umask does not clear bits
    - `read_dir`: `Ok(None)` for a missing path, names and kinds, no order
    - `try_lock_exclusive`: open or create with `mode`, `File::try_lock`, map `TryLockError::WouldBlock` to `Ok(None)`, and return the open file as the `Lock`
    - `FileMeta::dev` from `MetadataExt::dev`
    - `rename_no_replace` in a new `crates/mitm-fs/src/rename.rs`: `renameat2(AT_FDCWD, from, AT_FDCWD, to, RENAME_NOREPLACE)` on Linux and `renamex_np(from, to, RENAME_EXCL)` on macOS; map `EEXIST` to `AlreadyExists`, `ENOENT` to `NotFound`, and `EXDEV` to `CrossesDevices`; run it through `tokio::task::spawn_blocking` or the crate's existing blocking pattern
    - Add `libc` to `[workspace.dependencies]` and to the `mitm-fs` manifest in this task
    - Change `#![forbid(unsafe_code)]` to `#![deny(unsafe_code)]` in `lib.rs`, put `#![allow(unsafe_code)]` only in `rename.rs`, and give each unsafe call a `// SAFETY:` comment
    - _Requirements: 2.2, 2.3, 2.11, 2.12, 2.15, 10.5, 10.6_
  - [x] 2.3 Implement the four methods, `dev`, and the query helpers in `MemFs`
    - `Op` gains `CreateDir`, `RenameNoReplace`, `ReadDir`, and `TryLockExclusive`; `Call::to` also holds the destination of `RenameNoReplace`; all four are logged and honor `fail_on`
    - Same error kinds as the Adapter; `rename_no_replace` moves the inode, so a held `MemFile` handle keeps writing to the moved file
    - `set_device(prefix, dev)` (default device 1), `lock_held_elsewhere(path)`, and `entries(prefix)`; a `Lock` value releases its lock on drop
    - _Requirements: 2.2, 2.11, 2.12, 2.15, 2.16_
  - [x] 2.4 Add `freeze_after`, `on_call`, and `crash_image` to `MemFs`
    - `freeze_after(n)`: after `n` more calls every call fails with `ErrorKind::Other` and changes nothing
    - `on_call(hook)`: runs `hook(&Call)` before each call, so a test can advance a `FakeClock` or remove a directory
    - `crash_image(CrashKind::Process)` copies the whole tree; `CrashKind::PowerLoss` keeps file bytes up to the length at their last `sync_all` and keeps only the directory entries whose creation, rename, or removal was followed by a `sync_dir` of their parent, as the design's power-loss model states
    - Track durable state in `State` without changing the call log
    - _Requirements: 10.1, 10.8, 11.3_
  - [x] 2.5 Write the `MemFs` tests in `crates/mitm-testkit/tests/doubles.rs`
    - Each new method: success, `AlreadyExists`, `NotFound`, injected failure, and the call log entry
    - `rename_no_replace` leaves an existing target unchanged; `read_dir` of a missing path is `Ok(None)`; `try_lock_exclusive` twice gives `Ok(None)` the second time and succeeds again after the first `Lock` is dropped; `set_device` and `FileMeta::dev`
    - `freeze_after`, `on_call` ordering relative to the call, `Process` and `PowerLoss` images (an unsynced file and an unsynced rename are lost in a power-loss image and kept in a process image)
    - _Requirements: 2.2, 2.12, 2.15, 10.1, 10.8_
  - [x] 2.6 Write the Adapter tests in `crates/mitm-fs/tests/examples.rs`
    - Against a `tempfile` directory: `create_dir` (mode, `AlreadyExists`, `NotFound`), `rename_no_replace` (moves, `AlreadyExists` with the target unchanged, `NotFound`), `read_dir`, `try_lock_exclusive` from two handles, and `FileMeta::dev` equal for two entries of one directory
    - _Requirements: 2.2, 2.3, 2.11, 2.12, 2.15_
  - [x]* 2.7 Test the `CrossesDevices` mapping of `rename_no_replace`
    - Rename from the `tempfile` directory to `/dev/shm` when both exist and differ in `dev`, and skip with a printed reason otherwise
    - _Requirements: 2.2, 2.4_

- [x] 3. The Record crate and the `xtask` change (foundation amendment A7)
  - [x] 3.1 Let `mitm-record` depend on `mitm-ports`, and change `xtask` in the same task
    - `mitm-record` manifest: `mitm-ports.workspace = true`; add `mitm-record` to `[workspace.dependencies]` only when a crate first needs it (task 5.1)
    - `lib.rs`: `#![forbid(unsafe_code)]`, the lint block, `pub use mitm_ports::NormalizedHost;`, and one doc-only module file per module of the crate layout (`ids`, `text`, `payload`, `http`, `ws`, `sse`, `session`, `record`) so later tasks fill separate files
    - `xtask/src/graph.rs`: `RECORD_ALLOWED_DEPS` becomes `["bytes", "mitm-ports"]`; update the fixtures and the layering unit tests; add a test that `mitm-record` depending on `mitm-spool`, `mitm-capture`, or an Adapter is still reported as `record-dependencies`
    - Check `crate-map.md` already states the `mitm-ports` dependency, and check `README.md` for any text about the `record-dependencies` check
    - _Requirements: 1.5, 1.8_
  - [x] 3.2 Implement `ids.rs`
    - `RunId` (32 lowercase hex), `GeneratedId` (`<32 hex>-<16 hex>`), `IdGenerator` with an atomic counter, `SpoolTimestamp` from `SystemTime` with `render`, and a `parse` of the 26-character form
    - A pure civil-date conversion (days since 1970 to year, month, day) with no date-time dependency; construction rejects times before 1970 and after 9999-12-31T23:59:59.999999999Z
    - _Requirements: 1.11, 1.12, 1.16, 1.17_
  - [x] 3.3 Implement `text.rs` and `payload.rs`
    - Add `bytes.workspace = true` to the `mitm-record` manifest in this task
    - `Text` with `from_bytes` choosing `Utf8` or `Bytes`, `Field`, `Payload`, `SpillId`, and `PayloadTag` (`req`, `res`, `payload`, `decoded`, `trailing`, `undecoded`, `late`)
    - _Requirements: 5.11, 5.12, 8.1, 8.3_
  - [x] 3.4 Implement the Record structs in `http.rs`, `ws.rs`, `sse.rs`, and `session.rs`
    - One struct per kind with exactly the keys of "Element schema, version 1", `Option` for optional keys, and the enums of the schema (`end_reason` and the others) as Rust enums
    - _Requirements: 5.2, 5.9, 5.11, 5.13_
  - [x] 3.5 Implement `record.rs`
    - `Record`, `RecordKind` (twelve kinds with their fixed strings), `SessionBatching`, `BatchKey`, `record_identifier`, `batch_key`, and `Record::{kind, host, capture_time, sequence, ends_batch_key, payloads}`
    - Identifier forms of Requirement 1 criteria 13 and 14, built only from `[0-9A-Za-z._-]`
    - _Requirements: 1.13, 1.14, 1.17, 4.1, 4.4, 5.2_
  - [x] 3.6 Write the `mitm-record` tests
    - `crates/mitm-record/tests/prop_timestamp.rs`: for any time in range, `render` equals an independent computation that finds the date by counting years and months, and `parse` inverts `render`; out-of-range times are rejected (256 cases, the timestamp oracle of Property 3)
    - Unit tests: `RunId` and `GeneratedId` forms, `IdGenerator` never repeats, `record_identifier` splits at `_` into the components of its table row for all twelve kinds, `batch_key` for each kind and both Session batching modes, `ends_batch_key`
    - **Property 3 (timestamp part): Identifiers render to their defined components**
    - **Validates: Requirements 1.12, 1.13, 1.14, 1.16, 1.17**

- [x] 4. Checkpoint - foundation amendments A6 and A7 complete
  - Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo xtask check`
  - Check A6 and A7 in `.kiro/specs/mitm-logger-foundation/tasks.md` (the only edit to that file), and keep `README.md` and `crate-map.md` equal to the code
  - Ensure all tests pass, ask the user if questions arise.


- [x] 5. Spool configuration, layout, identifiers, and the YAML emitter
  - [x] 5.1 Create the `mitm-spool` crate skeleton and `config.rs`
    - Manifest: `mitm-record.workspace = true` and `mitm-ports.workspace = true`; add `mitm-record` and `mitm-spool` to `[workspace.dependencies]` here, by path
    - `lib.rs`: `#![forbid(unsafe_code)]`, the lint block, and `pub mod` for every module of the design's crate layout (`config`, `layout`, `yaml`, `element`, `compress`, `batch`, `landing`, `spill`, `journal`, `startup`, `task`, `error`), each a doc-only file except `config.rs` and `yaml/mod.rs` with `yaml/scalar.rs`
    - `config.rs`: `SpoolConfig` with the defaults of the design, `RawSpoolSettings`, `SpoolSettingError` naming the setting and the value, and `SpoolConfig::validate` with the ranges of Requirement 4 criteria 12 and 15, checked whether or not batching is enabled
    - Re-export `SessionBatching` from `mitm-record`
    - _Requirements: 4.11, 4.12, 4.15, 6.4, 9.8_
  - [x] 5.2 Write the Property 18 tests in `config.rs`
    - Add `proptest.workspace = true` to the `[dev-dependencies]` of `mitm-spool` in this task
    - For any value outside the range of each setting, including while batching is disabled, `validate` fails and the error names the setting and the value; for any valid values it succeeds and preserves them; unit test of the defaults (batching on, compression off, rotation on, 1,000, 60, 64 MiB, 1 MiB, per-host)
    - **Property 18: Invalid settings are rejected**
    - **Validates: Requirements 4.12, 4.15**
  - [x] 5.3 Implement `layout.rs`
    - `host_dir_name_bytes(&[u8])` using `mitm_ports::is_plain_dns_name`, `host_dir_name(&NormalizedHost)`, and the 255-byte limit error
    - Time_Bucket, Payload_Directory, and Payload_File paths from a `SpoolTimestamp` and a kind; `batch_identifier` for each Batch_Key kind; the Batch_File name with the run's extension; Staging_File names and the regular expression grammar of the design as hand-written matchers; `parse_ready_path` for manifest collection (no `..`, no absolute path, every component in its grammar)
    - _Requirements: 1.3, 1.4, 1.5, 1.6, 1.7, 1.8, 1.9, 1.10, 1.13, 1.15, 8.3, 8.9_
  - [x] 5.4 Write the Property 1 test in `crates/mitm-spool/tests/prop_layout.rs`
    - For any host, Record kind, and Finalize_Time, the Time_Bucket path has the UTC fields zero-padded, the kind directory matches the Record kind, the Payload_Directory is `ready/<host-dir>/payload`, and the Host_Directory does not depend on the port of any URL
    - **Property 1: Ready_Area paths have the defined shape**
    - **Validates: Requirements 1.3, 1.4, 1.5, 3.1, 8.9**
  - [x] 5.5 Write the Property 2 test in `crates/mitm-spool/tests/prop_layout.rs`
    - For any two different byte strings (arbitrary bytes, not only UTF-8), through `host_dir_name_bytes`, the names differ; each name uses only `[a-z0-9._-]`, is not `.` or `..`, has no `/`, equals the host for a Plain_DNS_Name, starts with `_` otherwise, and is at most 255 bytes for a host of at most 64 bytes; add fixed cases for `[::1]`, `[2001:db8::1]`, `::1`, the empty host, and a 300-byte host (too long, so no directory)
    - **Property 2: Host directory names are safe and injective**
    - **Validates: Requirements 1.6, 1.7, 1.8, 1.9**
  - [x] 5.6 Write the Property 3 test in `crates/mitm-spool/tests/prop_identifiers.rs`
    - For any Record and Batch, splitting the Record_Identifier and Batch_Identifier at `_` yields the components of its row in "Names in the Spool", the Batch_File name is the Batch_Identifier plus the run's single extension, and every name uses only `[0-9A-Za-z._-]` and is at most 255 bytes
    - **Property 3: Identifiers render to their defined components**
    - **Validates: Requirements 1.10, 1.12, 1.13, 1.14, 1.15, 1.17, 5.10, 8.3**
  - [x] 5.7 Implement the emitter in `yaml/mod.rs` and `yaml/scalar.rs`
    - `Node` (`Str`, `Int` checked to 9,007,199,254,740,991, `Bool`, `Seq`, `Map`), `write_document` (a `---` line, block style, two spaces per level, `[]` for an empty sequence), and `scalar::escape` with exactly the escape table of Requirement 5 criterion 4
    - No directive, tag, anchor, alias, flow mapping, comment, `...` marker, or null is ever written; long strings stay on one line
    - Unit tests: the key rule of Requirement 5 criterion 5 for a given key, escape of each class (quote, backslash, C0, C1, U+2028, U+2029, U+FEFF, U+FFFE, U+FFFF, astral), integer range
    - _Requirements: 5.1, 5.3, 5.4, 5.5, 5.13_
  - [x] 5.8 Implement `element.rs` and the base64 function
    - `to_node(&Record, &Payload encoding context)` writing every key of "Element schema, version 1" in the listed order, omitting absent keys and writing no null, with `text` and `payload` encodings, `fields` as sequences of `{name, value}` mappings, timestamps in the 26-character form, and `schema_version: 1`
    - A small RFC 4648 base64 encoder and decoder in `mitm-spool` (no crate)
    - Unit tests: every Element has `schema_version: 1`; the full key list obeys Requirement 5 criterion 5; base64 round trip and padding
    - _Requirements: 5.2, 5.9, 5.10, 5.11, 5.12, 5.13, 5.14, 8.4_

- [x] 6. Test support and the independent YAML 1.2 readers
  - [x] 6.1 Create `crates/mitm-spool/tests/support/mod.rs` and `records.rs`
    - `mod.rs` starts with `#![allow(dead_code)]` as `crates/mitm-http1/tests/support/mod.rs` does, declares `records`, `yaml12_strict`, `yaml12_saphyr`, `decode`, `crash`, `log_capture`, and `workload`, and every file except `records.rs` and `decode.rs` is a doc-only stub that a later task fills
    - `decode.rs` holds the common `YamlTree` type (`Str`, `Int`, `Bool`, `Seq`, `Map` with key order kept)
    - `records.rs`: proptest strategies for all twelve kinds, every optional key present and absent, UTF-8 and non-UTF-8 text and payloads (empty included), control characters, U+2028, U+FEFF, astral characters, repeated and mixed-case header names, payloads above and below the Inline_Payload_Limit, hosts of arbitrary bytes, and the `yaml_special_headers` strategy (names and values from the design's list: `yes`, `no`, `y`, `n`, `on`, `off`, `true`, `false`, `null`, `Null`, `~`, `0o17`, `0x1F`, `12`, `-3`, `1e3`, `.inf`, `.nan`, empty and whitespace strings, strings starting with `-`, `?`, `:`, `#`, `&`, `*`, `!`, `|`, `>`, `%`, `@`, or a backtick, strings with `: ` and ` #`, control characters, U+2028, U+FEFF, non-ASCII text, and non-UTF-8 bytes)
    - Declare no new dependency here: `mitm-testkit` and `tracing-subscriber` are added by task 8.8, where code first uses them
    - Generators build valid Records directly with no `prop_assume!`
    - _Requirements: 11.1, 5.11, 5.12_
  - [x] 6.2 Write the strict reader `support/yaml12_strict.rs` and its tests in `tests/yaml12_strict.rs`
    - Reads exactly the subset of the design: `---` markers, block mappings and sequences with two-space indentation, double-quoted scalars with exactly the escape table, plain decimal integers in range, plain `true` and `false`, and plain lowercase keys of 1 to 64 characters outside the excluded list; returns the common `YamlTree` or an error with the line number
    - Rejects a directive, tag, anchor, alias, flow collection, null or `~`, comment, single-quoted or plain string value, escape outside the table, duplicate key, excluded or non-lowercase key, tab, byte order mark, out-of-range, signed, or non-decimal integer, and wrong indentation
    - Tests: one accepted example per construct, one rejected input per item of that list, and every Batch_File the emitter produces for the synthetic Records is accepted
    - _Requirements: 5.1, 5.3, 5.4, 5.5, 11.2_
  - [x] 6.3 Write the `saphyr` reader `support/yaml12_saphyr.rs`
    - Add `saphyr` (and `saphyr-parser` if it is a separate crate) to `[workspace.dependencies]` and to the `[dev-dependencies]` of `mitm-spool` in this task, pinned after checking the current version
    - Load a multi-document stream and convert to the common `YamlTree`, resolving plain scalars with the YAML 1.2 core schema; run `cargo tree` to confirm no Denied_Crate and that `saphyr` is a dev-dependency only
    - _Requirements: 5.7, 11.2_
  - [x] 6.4 Implement `support/decode.rs`: `YamlTree` to `Record`
    - Reads every kind, decodes `text` and `payload` per their label, reads `host` as a string or labelled base64 and builds it with `NormalizedHost::from_normalized`, and reads `file` payloads through a caller-supplied function that returns the Payload_File bytes
    - _Requirements: 5.7, 5.12, 8.4_
  - [x] 6.5 Write the escape-table test in `crates/mitm-spool/tests/escape_table.rs`
    - Every code point from U+0000 to U+10FFFF except surrogates goes through `escape`, and each result parses with both readers back to the same character
    - _Requirements: 5.3, 5.4_
  - [x] 6.6 Write the Property 19 test in `crates/mitm-spool/tests/prop_yaml.rs`
    - For any Records, the Batch_File bytes are UTF-8 with no byte order mark, every document starts with `---` and has a mapping root, there is no directive, tag, anchor, alias, flow mapping, document end marker, or null, every string is double-quoted with exactly the allowed escapes, every key fits Requirement 5 criterion 5 and is unique in its mapping, and every other scalar is an in-range plain integer, `true`, or `false`; for any string, `escape` followed by a double-quoted parse returns the string
    - **Property 19: The emitter writes only the allowed YAML**
    - **Validates: Requirements 5.1, 5.3, 5.4, 5.5, 5.13**
  - [x] 6.7 Write the reference Elements fixture and `crates/mitm-spool/tests/reference_elements.rs`
    - Copy the design's reference stream to `crates/mitm-spool/tests/fixtures/reference-elements.yaml` byte for byte and build the matching twelve Records
    - The test requires the fixture to equal `element::to_node` output through `write_document`, both readers to parse it, and the YAML block between the fence markers of `.kiro/steering/project/spool-format.md` to equal the fixture byte for byte
    - _Requirements: 5.2, 5.15_

- [x] 7. Checkpoint - Record model, emitter, and readers
  - Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo xtask check`
  - Ensure all tests pass, ask the user if questions arise.

- [x] 8. The Spool_Writer
  - [x] 8.1 Implement `error.rs` and `compress.rs`
    - `error.rs`: `StartupError` (`AlreadyRunning`, `CrossDevice`, `CheckFile`, `Journal`, `Io` with path and cause) and `BatchFailure` for logging, both with hand-written `Display` and `Error`
    - `compress.rs`: `FrameWriter` over `zstd::stream::raw::Encoder` with level 3, `WindowLog` 23, checksum on, no dictionary, a flush after every Element, and `finish`
    - Add `zstd` to `[workspace.dependencies]` (`default-features = false`) and to `mitm-spool`; run `cargo tree`, check for Denied_Crates, and confirm the static link of `zstd-sys` builds on this machine (the four-runner check is the CI run of task 12)
    - Unit tests: output after each `element` call holds every input byte so far (Requirement 4 criterion 14), the frame decodes with `zstd::stream::decode_all`, and the frame header window is at most 8 MiB
    - _Requirements: 4.14, 6.1, 6.2_
  - [x] 8.2 Implement `journal.rs`
    - Add `tokio` (`rt`, `sync`, `macros`) and `tracing` to the `mitm-spool` manifest in this task
    - The journal task and its messages (`Manifest`, `Journal`, `DropManifest`, rotate, shutdown) with reply channels; Journal_File naming through `Clock::now` with the "latest plus 1 ns" rule over `read_dir`; creation with `create_new` mode `0o600`; one `write_all` per complete line; rotation at 64 MiB or one hour of `Clock::monotonic` when enabled; SIGHUP rotation; the retry on a new Journal_File and the failed reply; Landing_Manifest files in the Tmp_Area (`create_new` on the first line, one `write_all` per line, no sync, removed by `DropManifest`)
    - Hold the newest Journal_File's `WritableFile` open and append through it, never by path, so an external rename does not redirect the appends
    - One `close_current` step that drops the handle of the current Journal_File and writes nothing; a replacement Journal_File is created only after it has returned, rotation calls it before the next Journal_Line, SIGHUP calls it and creates the replacement at once, and `Shutdown` calls it after the last Journal_Line and creates no replacement; an append failure drops the failed file's handle and replaces the file under Requirement 9 criterion 11; the writer appends only to the newest Journal_File it created
    - Never `sync_all` a Journal_File, and append only to files created in this run
    - Unit tests: the handle of a Journal_File is dropped before the replacement's `create_new` in the call log, and nothing is written to any Journal_File but the newest one the writer created
    - _Requirements: 7.3, 9.1, 9.2, 9.3, 9.4, 9.5, 9.6, 9.7, 9.8, 9.9, 9.10, 9.11, 9.12, 9.19_
  - [x] 8.3 Implement `batch.rs`
    - `OpenBatch`: Batch_Open_Time (raised to the key's previous one), Batch_Identifier, `create_new` of `tmp/batch_<run>_<counter>.tmp` mode `0o600`, Element write through `to_node`, `write_document`, and the `FrameWriter` when compressing, the Element count and the uncompressed byte count, and the triggers in the order of Requirement 4 criterion 6 (batching disabled, record limit, byte limit, closing Record); the age deadline in monotonic time
    - An Element larger than the byte limit is written whole
    - _Requirements: 4.1, 4.2, 4.3, 4.4, 4.6, 4.8, 4.13, 4.14, 1.19, 6.3_
  - [x] 8.4 Implement `landing.rs`
    - The landing steps of the design: finish the frame, `sync_all`, manifest line, Finalize_Time selection (non-decreasing within the run through a shared `Mutex`, the 1-second reselection rule, a clock reading directly before each `create_dir` or rename), top-down `create_dir` mode `0o700` treating `AlreadyExists` as present, `rename_no_replace` with at most 3 attempts and the `NotFound` retry, the `sync_dir` flushes of Requirement 10 criterion 6, the Journal_Line, and the Spill_File cleanup
    - The one failure path ("Failing a Batch"): delete the Tmp_Area file, the Ready_Area files named by the manifest, the Spill_Files, and the manifest, log `batch_id`, `elements`, and `cause`, clear the open Batch
    - A host directory name over 255 bytes creates no directory and fails the Batch
    - _Requirements: 1.18, 2.1, 2.2, 2.3, 2.4, 2.5, 3.1, 3.2, 3.3, 3.4, 3.5, 3.6, 4.7, 6.2, 6.6, 9.11, 9.12, 10.5, 10.6, 1.9_
  - [x] 8.5 Implement `spill.rs`
    - `SpillFile` with `write_all`, `finish` (`sync_all`, close, return `Payload::Spilled`), and `discard`; Spill_File creation in the Tmp_Area with mode `0o600`
    - The payload move of the append step: manifest line first, missing `ready/<host-dir>` and `payload` directories with `create_dir` mode `0o700`, `rename_no_replace` to `<record-id>_<tag>.bin`, `sync_dir` of the Payload_Directory and the parent of the highest directory created; on failure delete the Payload_Files already moved for that Record and drop the Record
    - _Requirements: 1.19, 8.1, 8.2, 8.3, 8.4, 8.5, 8.6, 8.9, 10.7_
  - [x] 8.6 Implement `startup.rs`
    - The nine steps of the design: Spool `create_dir` (no parent creation) and directory check, the advisory lock before any other change, `tmp`, `ready`, and `journal`, the same-device comparison, the check file (`create_new`, write, `sync_all`, remove), the Landing_Manifest collection (`read_dir` of the Tmp_Area only, complete well-formed lines only, `NotFound` ignored), the Staging_File sweep (only names of the grammar, a failed delete logged and skipped), and the first Journal_File
    - When the config is `None`, no Port call at all
    - _Requirements: 1.1, 2.11, 2.12, 2.13, 2.14, 2.15, 2.16, 2.17, 7.4, 7.5, 9.1, 9.13, 10.9_
  - [x] 8.7 Implement `task.rs` and the public API in `lib.rs`
    - `SpoolHandle` (`append`, `create_spill`, `rotate_journal`, `shutdown`, and `flush_for_test` behind the `test-support` feature), `SpoolWriter::start`, the dispatcher, and one Batch_Key task per key that loops on its channel and `Clock::sleep` until the age deadline and finishes each landing before the next Record
    - A per-connection key's task ends after its closing Record's Batch lands; shutdown appends pending Records, finalizes every open Batch, lands or fails each, and appends every Journal_Line before the handle's `shutdown` returns
    - `[features] test-support = []` and the self dev-dependency of the design's "Dependency rules"; if `cargo xtask check` rejects the self-edge, make `flush_for_test` a `#[doc(hidden)]` public method and record that in `design.md`
    - A closed channel makes `append` log and drop the Record
    - _Requirements: 2.8, 2.9, 2.17, 4.1, 4.4, 4.5, 4.7, 7.7, 9.4, 9.16_
  - [x] 8.8 Implement the test harness in `tests/support/`
    - `log_capture.rs`: add `tracing-subscriber.workspace = true` and `mitm-testkit.workspace = true` to the `[dev-dependencies]` of `mitm-spool` here; a fmt subscriber writing to a shared buffer, run with `tracing::subscriber::with_default` around a `current_thread` runtime
    - `workload.rs`: build a `MemFs`, a `FakeClock`, an `IdGenerator`, and a `SpoolConfig`; run a generated list of steps (append Record, create and finish a spill payload, advance the clock, advance wall only, rotate the journal, rename the current Journal_File as an external tool would, remove a Journal_File, shutdown) through `SpoolHandle` and `flush_for_test`; return the tree, the call log, and the log text
    - `crash.rs`: sweep a workload over every call index with `freeze_after` and `crash_image`, restart a `SpoolWriter` on the image, and read every Ready_Area file back through the two readers and the decoder
    - `journal_reader.rs`: a reference reader of the Consumer contract (ignore a final fragment without LF, classify a Journal_File final only when a Journal_File with a later 26-character timestamp prefix exists), used by the Property 29 test
    - _Requirements: 11.1, 11.3, 11.4, 11.9_

- [x] 9. Checkpoint - the writer builds and passes
  - Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo xtask check`
  - Ensure all tests pass, ask the user if questions arise.

- [x] 10. Example tests
  - [x] 10.1 Write `crates/mitm-spool/tests/examples_startup.rs`
    - `spool_root_holds_only_tmp_ready_journal_lock`, `creates_missing_dirs_0700_and_nothing_above_spool`, `cross_device_spool_fails` (through `MemFs::set_device`), `not_a_directory_and_check_file_failures`, `second_process_exits_without_touching_the_spool` (the call log after the lock attempt is empty), `tree_contains_only_allowed_entries` (grammar check of every path after a mixed workload), `no_spool_path_no_access` (empty call log), and `earlier_staging_files_are_deleted` (none reaches the Ready_Area)
    - _Requirements: 1.1, 2.11, 2.12, 2.13, 2.15, 2.16, 2.17, 11.6_
  - [x] 10.2 Write `crates/mitm-spool/tests/examples_batching.rs`
    - `writes_continue_with_thousands_of_files_and_no_consumer` and `element_is_written_before_next_record` (the call log shows the Element's `write_all` before the next Record is handled)
    - _Requirements: 2.9, 4.14_
  - [x] 10.3 Write `crates/mitm-spool/tests/examples_payload.rs`
    - `payload_many_times_the_limit`: a payload many times the Inline_Payload_Limit gives a Payload_File with exactly the bytes sent, and its Element has the label `file`, the relative path, and the correct length, with compression on and off
    - `external_removal_does_not_stop_writing`: removing a Payload_File and a Batch_File from the Ready_Area at any time does not stop later writes
    - _Requirements: 8.1, 8.4, 8.10, 11.5_
  - [x] 10.4 Write `crates/mitm-spool/tests/examples_journal.rs`
    - `old_journal_removed_externally`: removing an earlier Journal_File does not stop appends to the current one
    - `newest_journal_is_never_final`: the reference reader classes the newest file as not final, and the same file final once a rotation, SIGHUP, or a later run creates a newer Journal_File
    - `no_append_to_older_journal`: after rotation or SIGHUP, no `write_all` goes to the older Journal_File, and its handle was dropped before the new file was created
    - _Requirements: 9.17, 9.19_

- [x] 11. Correctness properties of the writer
  - [x] 11.1 Write the Property 4 test in `crates/mitm-spool/tests/prop_identifiers.rs`
    - For any sequence of simulated runs on one Spool, each with its own random `RunId`, and any workload, with a simulated Consumer deleting Batch_Files between runs, no two Record_Identifiers, Batch_Identifiers, generated ids, or Staging_File names are equal when compared without regard to ASCII case, and every generated id has the form `<32 lowercase hex>-<16 lowercase hex>`
    - **Property 4: Identifiers never repeat across runs**
    - **Validates: Requirements 1.11, 1.16, 2.10, 7.3**
  - [x] 11.2 Write the Property 5 test in `crates/mitm-spool/tests/prop_modes.rs`
    - For any landing sequence over directories partly pre-created with arbitrary modes, with another writer creating a directory between two calls (`MemFs::on_call`), every directory the writer creates has mode 0700, every pre-existing directory keeps its mode, a concurrently created directory is treated as existing, and every Batch_File, Spill_File, and Payload_File has mode 0600 in the Tmp_Area and in the Ready_Area
    - **Property 5: Directory and file modes**
    - **Validates: Requirements 1.18, 1.19, 8.2**
  - [x] 11.3 Write the Property 6 test in `crates/mitm-spool/tests/prop_staging.rs`
    - For any workload, every Ready_Area file got there through one `rename_no_replace` from a Tmp_Area Staging_File and never through `create_new`, `write_all`, or a copy; before a Batch_File's rename the call log shows every Element written, the frame finished, its `sync_all`, the rename and directory flush of every Payload_File it references, and its manifest line; every Staging_File is created directly in the Tmp_Area
    - **Property 6: Nothing reaches the Ready_Area before it is complete and flushed**
    - **Validates: Requirements 1.2, 2.1, 2.2, 7.1, 7.2, 8.5, 9.12, 10.5, 10.7**
  - [x] 11.4 Write the Property 7 test in `crates/mitm-spool/tests/prop_staging.rs`
    - For any workload that ends successfully, after a Batch_File's rename no Port call names that file or a Payload_File its Elements reference, apart from the deletions of Requirements 8.6, 8.7, 9.11, and 9.13, and no call removes or renames a Ready_Area directory
    - **Property 7: Landed files are never touched again**
    - **Validates: Requirements 2.6, 2.7, 8.9**
  - [x] 11.5 Write the Property 8 test in `crates/mitm-spool/tests/prop_failures.rs`
    - For any workload and any single `(Op, nth)` call that `MemFs::fail_on` fails, including serialization, compression, write, `sync_all`, `create_dir`, and rename calls, the Ready_Area and Tmp_Area hold no file of the affected Batch, one log entry names its Batch_Identifier, Element count, and cause, none of its Records is in another Batch_File, and every other Batch, including later Batches of the same key, lands with its Records; a failed payload move drops only that Record and deletes its moved Payload_Files; the destination-exists case and the `FrameWriter` failure are covered by explicit cases
    - **Property 8: A failure at any Port call drops only its own Batch**
    - **Validates: Requirements 2.3, 2.4, 2.18, 6.6, 8.6**
  - [x] 11.6 Write the Property 9 test in `crates/mitm-spool/tests/prop_failures.rs`
    - For any Batch that fails after one or more of its Records' Payload_Files were moved, every such Payload_File is absent from the Ready_Area afterward
    - **Property 9: A failed Batch takes its Payload_Files with it**
    - **Validates: Requirements 8.7**
  - [x] 11.7 Write the Property 10 test in `crates/mitm-spool/tests/prop_time_buckets.rs`
    - For any sequence of clock readings, including backward jumps, and any directory removals between calls, each Batch_File lands in the Time_Bucket of its Finalize_Time regardless of its Batch_Open_Time and Capture_Times, Finalize_Times are non-decreasing within a run and the first equals its reading, a reading more than 1 second after the selected bucket's minute moves the next call to the new bucket without counting as an attempt, at most 3 rename attempts are made per Batch_File, missing directories are recreated, and every `create_dir` and rename is directly preceded by a clock reading with no other Port call for that Batch between; include the three boundary examples of Requirement 3 criterion 1 (14:05:59.999999999, 14:06:00.000000000, and the next day's 00:00:00.000000000)
    - **Property 10: Finalize_Time selection and rename retries**
    - **Validates: Requirements 2.5, 3.1, 3.2, 3.3, 3.4**
  - [x] 11.8 Write the Property 11 test in `crates/mitm-spool/tests/prop_time_buckets.rs`
    - For any workload whose clock never goes back and whose every Port call takes at most 4 seconds of simulated latency (`MemFs::on_call` advancing the `FakeClock`), no `create_dir` or rename call for a minute, hour, or day directory completes later than 5 seconds after the end of that minute, hour, or day, including when a test removes the directory just before the call
    - **Property 11: Sealed Time_Buckets receive nothing**
    - **Validates: Requirements 3.5, 3.6**
  - [x] 11.9 Write the Property 12 test in `crates/mitm-spool/tests/prop_batching.rs`
    - For any interleaving of Records from many Batch_Keys, each Batch_File holds Records of one Batch_Key in append order, each key has at most one open Batch, per-host Session Records share Batches named `T_G`, and per-session Batches are named `T_G_S`
    - **Property 12: Batches follow their Batch_Key**
    - **Validates: Requirements 1.4, 4.1, 1.13, 1.15**
  - [x] 11.10 Write the Property 13 test in `crates/mitm-spool/tests/prop_batching.rs`
    - For any record limit, byte limit, age limit, batching setting, and sequence of Records and clock advances, each Batch is finalized exactly at the first of the Element count reaching the limit, the byte count reaching the limit, the age limit passing in monotonic time, a closing Record, or (batching disabled) its first Element, and no Element is appended after that; an Element larger than the byte limit is written whole
    - **Property 13: The first trigger finalizes, and only then**
    - **Validates: Requirements 4.2, 4.3, 4.4, 4.6, 4.8, 4.13**
  - [x] 11.11 Write the Property 14 test in `crates/mitm-spool/tests/prop_batching.rs`
    - For any sequence of `FakeClock::set_wall` jumps, forward or backward, during an open Batch, the Batch finalizes when the monotonic time since its first Element reaches the Batch_Age_Limit, and journal rotation by age fires after one hour of monotonic time
    - **Property 14: Ages ignore the wall clock**
    - **Validates: Requirements 4.3, 9.7**
  - [x] 11.12 Write the Property 15 test in `crates/mitm-spool/tests/prop_batching.rs`
    - For any WebSocket connection, SSE_Stream, or per-session Session whose Records span several Batch_Files and Time_Buckets, with clock jumps backward, walking the Time_Buckets in byte-wise path order, the file names in byte-wise order, and the Elements in list order gives strictly increasing sequence numbers, and each key's renames happen one after another in the order the Batches were opened
    - **Property 15: Per-connection Batch_Files list Records in order**
    - **Validates: Requirements 4.7, 4.10**
  - [x] 11.13 Write the Property 16 test in `crates/mitm-spool/tests/prop_batching.rs`
    - For any workload where every Port call for a Batch_File together takes at most 500 ms of simulated latency and each Batch is at most 1 MiB uncompressed, every Element is in the Ready_Area no later than 1 second after the later of the Batch_Age_Limit passing since its Record was appended and its key's previous Batch finishing its rename
    - **Property 16: Placement within the age bound**
    - **Validates: Requirements 4.9**
  - [x] 11.14 Write the Property 17 test in `crates/mitm-spool/tests/prop_shutdown.rs`
    - For any set of open Batches and pending Records when `shutdown` is called, every Record is appended, every Batch has landed or failed, every landed Batch_File has a Journal_Line, and the Tmp_Area holds no Staging_File of the run
    - **Property 17: Graceful_Shutdown leaves nothing behind**
    - **Validates: Requirements 4.5, 7.7, 9.16**
  - [x] 11.15 Write the Property 20 test in `crates/mitm-spool/tests/prop_yaml.rs`
    - For any Record, write it, then read the Batch_File with `saphyr` and with the strict reader and decode with `support/decode.rs`; each gives back an equal Record; inline payloads decode per their label, file payloads are read from their Payload_File with the stated length, header lists keep order, case, and repeats, the `yaml_special_headers` generator is used alone and mixed with ordinary fields in header fields, Trailers, and interim header lists, non-UTF-8 byte strings and hosts of arbitrary bytes come back exactly, every envelope key has the same name and meaning in every kind, and every payload larger than the Inline_Payload_Limit is a `file` payload holding exactly its bytes with compression on and off; the two readers' trees are equal for every produced Batch_File
    - **Property 20: Records round-trip through their Elements**
    - **Validates: Requirements 5.2, 5.6, 5.7, 5.9, 5.11, 5.12, 8.1, 8.4**
  - [x] 11.16 Write the Property 22 test in `crates/mitm-spool/tests/prop_compression.rs`
    - For any Batch with compression enabled, the file is named `.yaml.zst` and holds exactly one Zstandard frame (frame magic number first, window descriptor at most 8 MiB, no dictionary id, the frame ends at the last byte), and decompressing it gives exactly the bytes of the same Batch written with compression disabled, named `.yaml`
    - **Property 22: Compressed Batch_Files are one bounded zstd frame**
    - **Validates: Requirements 6.1, 6.2, 6.3, 6.5**
  - [x] 11.17 Write the Property 23 test in `crates/mitm-spool/tests/prop_crash.rs`
    - For any workload and any call index `n`, `freeze_after(n)` plus a `Process` crash image and a new run on it gives a Ready_Area where every file is a complete Payload_File or a Batch_File that decompresses and parses with no missing or trailing bytes, no Element of a Batch whose rename had not completed exists, every Batch_File whose rename completed is byte for byte as at the rename (or was removed with its Payload_Files by the collection when its Journal_Line was never appended), and for each connection or Session the presence of sequence number n > 0 implies the presence of n − 1; afterward the Tmp_Area holds no Staging_File of the killed run, every Journal_File of the killed run is unchanged with only complete Journal_Lines except possibly a final partial line in the newest, the new run appended nothing to it, and the new Journal_File's name sorts after every earlier one; include the kill between the rename and the Journal_Line append
    - **Property 23: An abrupt kill at any call leaves a valid Ready_Area**
    - **Validates: Requirements 2.14, 7.4, 8.8, 9.3, 9.13, 9.14, 10.1, 10.2, 10.3, 10.4, 10.9, 11.3, 11.7**
  - [x] 11.18 Write the Property 24 test in `crates/mitm-spool/tests/prop_crash.rs`
    - For any workload and any call index `n`, a `PowerLoss` crash image after `n` calls holds only complete Batch_Files and Payload_Files in the Ready_Area and every Payload_File that a present Batch_File references; restarting on it performs only the collection and the sweep and lists no Ready_Area directory
    - **Property 24: A power loss at any call leaves complete files**
    - **Validates: Requirements 9.15, 10.6, 10.8, 10.9**
  - [x] 11.19 Write the Property 25 test in `crates/mitm-spool/tests/prop_startup.rs`
    - For any Tmp_Area holding Landing_Manifests whose lines name existing and absent Ready_Area files, malformed paths, and paths with `..`, some ending without LF, plus other Staging_Files and non-Staging_File names, startup deletes exactly the existing files named by complete well-formed lines and then every Staging_File, leaves every other name, calls `read_dir` only on the Tmp_Area and the Journal_Directory, and never `read`s a Journal_File; a Staging_File that cannot be deleted is logged and startup continues
    - **Property 25: Startup collection deletes only what manifests name**
    - **Validates: Requirements 2.14, 7.4, 7.5, 9.13**
  - [x] 11.20 Write the Property 26 test in `crates/mitm-spool/tests/prop_journal.rs`
    - For any workload with injected journal append failures, every Journal_Line names a Batch_File that was in the Ready_Area when the line was appended, after its rename and directory flush, in the order the renames completed, each as one `write_all` of the complete line from the journal task only; a file in the Ready_Area at the end of a graceful run has exactly one Journal_Line; when an append and its retry on a new Journal_File both fail, the Batch_File and its Payload_Files are gone from the Ready_Area; no `sync_all` is issued on a Journal_File and Journal_Files hold nothing but Journal_Lines, each beginning with `ready/`
    - **Property 26: The journal lists exactly the landed Batch_Files**
    - **Validates: Requirements 9.4, 9.5, 9.6, 9.10, 9.11**
  - [x] 11.21 Write the Property 27 test in `crates/mitm-spool/tests/prop_journal.rs`
    - For any set of existing Journal_File names, any clock reading (including one earlier than existing names), and any sequence of rotations and SIGHUP requests, each new Journal_File's name is the 26-character timestamp, `_`, the pid, and `.log`, and sorts byte-wise after every name that existed when it was created; the writer appends only to files it created, only to the newest of them, and leaves every earlier file unchanged
    - **Property 27: Journal_File names sort in creation order**
    - **Validates: Requirements 9.1, 9.2, 9.3, 9.7, 9.9**
  - [x]* 11.22 Smoke-test the writer on a multi-thread runtime in `crates/mitm-spool/tests/examples_runtime.rs`
    - Run one mixed workload under `#[tokio::test(flavor = "multi_thread")]` with `MemFs` and `FakeClock` and check the same tree invariants as the example tests; the design's properties use `current_thread`
    - _Requirements: 4.1, 4.7_
  - [x] 11.23 Write the Property 29 test in `crates/mitm-spool/tests/prop_journal.rs`
    - For any workload with built-in rotation enabled or disabled, any sequence of SIGHUP requests, a shutdown or none, an arbitrary rename of the current Journal_File through the Port, and a failure injected at each `(Op, nth)` pair on a Journal_File, with the reference reader of `support/journal_reader.rs` evaluated after every call: a file classed final (a later timestamp prefix exists) receives no later `write_all`; the handle of a file is dropped before the `create_new` of the next one and no `write_all` goes to any file but the newest created; the newest file is never classed final; between the rename and SIGHUP the renamed file is not final and keeps receiving every Journal_Line in order; after SIGHUP the new file has a later timestamp and the reader returns from the two files exactly the Journal_Lines the run appended, each once, in order; removing the renamed file before SIGHUP still lets SIGHUP create the new file and later Journal_Lines reach it
    - **Property 29: The finality rule never calls a file final while the writer can append to it**
    - **Validates: Requirements 9.7, 9.9, 9.11, 9.16, 9.17, 9.19, 11.9**

- [x] 12. Checkpoint - the spool crates are complete
  - Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo xtask check`, and confirm the CI run builds `zstd-sys` on all four runners (Linux x86_64, Linux aarch64, macOS x86_64, macOS aarch64) when the branch is pushed
  - Ensure all tests pass, ask the user if questions arise.

- [x] 13. Settings, startup wiring, signals, and the process tests (foundation amendment A8)
  - [x] 13.1 Add the spool settings to `mitm-logger`
    - Add `mitm-spool.workspace = true` and `mitm-record.workspace = true` to the `mitm-logger` manifest in this task
    - `config.rs`: a `[spool]` section (`path`, `batching`, `batch_record_limit`, `batch_age_limit`, `batch_byte_limit`, `inline_payload_limit`, `compression`, `session_batching`, `journal_rotation`) with `deny_unknown_fields`, the matching `Overrides` and `Settings` fields, `resolve` for each (flag, then Config_File, then default), and validation through `SpoolConfig::validate`; an invalid value is reported as `invalid setting <setting> = "<value>": <reason>`, exit status 2, before the CA load and any listener; the spool path must be absolute and non-empty
    - `cli.rs`: the flags `--spool-path`, `--batching`, `--batch-record-limit`, `--batch-age-limit`, `--batch-byte-limit`, `--inline-payload-limit`, `--compression`, `--session-batching`, and `--journal-rotation`, global like the existing flags, the booleans taking an explicit `true` or `false`, each with help text
    - `commands.rs`: `CommandError` gains `Spool(StartupError)`, mapped to `EXIT_FAILURE`
    - Extend `config_props_precedence.rs` and `config_props_invalid.rs` and the unit tests for the new settings
    - README step: add the settings and flags to the README tables, run `mitm-logger --help` and one example per setting, and check each default, key, and flag against `config.rs` and `cli.rs`
    - Add the nine rows to the table in `.kiro/steering/project/ca-and-configuration.md` in this task
    - _Requirements: 2.17, 4.11, 4.12, 4.15, 6.4, 9.8_
  - [x] 13.2 Wire the writer into `run`
    - Read 16 bytes from `/dev/urandom` with `std::fs` in the binary for the `RunId`, create the `IdGenerator`, and call `SpoolWriter::start` with `RealFileSystem`, `SystemClock`, the config, and `std::process::id()` after the CA load and before any listener; a `StartupError` is logged and exits with status 1; no spool path means no writer and no file access
    - Register a `Shutdown` hook that calls `SpoolHandle::shutdown`, and remove the `#[expect(dead_code)]` attribute of `shutdown.rs` that this use fulfils
    - Handle SIGHUP with `tokio::signal::unix` outside the shutdown signals and call `rotate_journal`, without starting a shutdown
    - README step: describe `run` with a Spool path (journal file, directories, SIGHUP and the newer Journal_File that acknowledges it, shutdown), and run it to confirm the files and the exit status
    - _Requirements: 2.11, 2.17, 4.5, 9.1, 9.9, 9.16_
  - [x] 13.3 Write `crates/mitm-logger/tests/spool_settings.rs`
    - Run the binary with each invalid spool setting from a flag and from the Config_File (exit 2, the message names the setting and the value, no CA load, no file created), with an unusable Spool path (a file in its place: exit 1, path and cause in the message), and with a relative Spool path (exit 2)
    - _Requirements: 4.12, 4.15, 2.13_
  - [x] 13.4 Write `crates/mitm-logger/tests/spool_run.rs`
    - Start `run` with a Spool path, check the directories, the lock, and the first Journal_File with a name that sorts and ends in `_<pid>.log`, rename the first Journal_File and check that later Journal_Lines still reach it, send SIGHUP and check a second Journal_File with a later timestamp and that the first receives nothing more, send SIGTERM and check an empty Tmp_Area and exit 0; start a second process on the same Spool and check it exits non-zero without creating anything
    - _Requirements: 2.15, 7.7, 9.1, 9.9, 9.16, 11.10_
  - [x] 13.5 Write `crates/mitm-logger/tests/spool_crash.rs`
    - The test binary re-executes itself as a child with an environment variable that selects a kill point (before and after the Payload_File rename, before and after the Batch_File rename, and between the rename and the Journal_Line append); the child runs the Spool_Writer on `RealFileSystem` in a `tempfile` directory through a wrapper `FileSystem` that prints a kill-point marker and blocks on the selected call; the parent reads the marker and kills the child with `Child::kill` (SIGKILL)
    - The parent then starts a new Spool_Writer on the directory and checks Requirement 10 criteria 1 to 4, that the Batch_File and its Payload_Files are gone after `kill_between_rename_and_journal_line`, that the earlier Journal_File is byte for byte unchanged, and that the new Journal_File name sorts after it; add `next_run_journal_sorts_after_killed_run`, which kills the child with the Journal_File open and checks that the next run creates a Journal_File that sorts after the newest Journal_File of the killed run
    - The wrapper `FileSystem` forwards every method and associated type to `RealFileSystem`
    - _Requirements: 10.1, 10.2, 10.3, 10.4, 11.3, 11.7, 11.10, 9.13_

- [x] 14. Checkpoint - the binary and the process tests
  - Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo xtask check`
  - Ensure all tests pass, ask the user if questions arise.

- [x] 15. Steering review, README, design sync, and spec status
  - [x] 15.1 Review `.kiro/steering/project/spool-format.md` against the code
    - Check the layout, the names, the identifier forms, the Journal_File format and the Consumer reading rules (finality, rename race) against `journal.rs`, the Element rules, the schema version rule, and the reference Elements against `layout.rs`, `element.rs`, and the fixture; fix what differs, bump the document version when a rule changes, and confirm `reference_elements.rs` still passes
    - _Requirements: 5.15, 9.19_
  - [x] 15.2 Review and update the practice steering
    - `.kiro/steering/practices/code-quality/testing-with-port-doubles.md`: the crash-image technique (`freeze_after`, `crash_image` for process kill and power loss), call-latency hooks with `on_call`, the self-re-executing real-kill test, and the independent-reader technique
    - `.kiro/steering/practices/code-quality/hexagonal-ports-and-adapters.md`: long-running Domain_Core tasks use `tokio::spawn` and `Clock::sleep`, never `tokio::time`; the new Port methods
    - `.kiro/steering/practices/code-quality/dependency-policy.md`: `saphyr` as test tooling, `libc` in an Adapter for no-replace rename, `zstd` for compression, and the no-dependency-before-its-code rule from the unused-dependency lints
    - _Requirements: 11.1, 11.3, 11.4_
  - [x] 15.3 Review the project steering
    - `.kiro/steering/project/crate-map.md`: the `mitm-ports` row lists `target.rs`, the `mitm-record` and `mitm-spool` roles and dependencies match the manifests, and `xtask`'s `RECORD_ALLOWED_DEPS` equals the text
    - `.kiro/steering/project/glossary.md`: check that Journal_File and Journal_Line match `journal.rs`; change it again only if a term was added or its meaning changed
    - `.kiro/steering/project/ca-and-configuration.md`: the nine settings rows match `config.rs`, and the exit statuses table needs no new row
    - `.kiro/steering/project/relay-and-tap-contract.md`: check it still matches where `NormalizedHost` lives
    - _Requirements: 1.5, 1.8_
  - [x] 15.4 Update `README.md` for the finished spec
    - Settings tables and flags (checked in 13.1), the Spool layout and file names, the journal and SIGHUP, the crash behavior in one paragraph, the "built" and "planned" lists (the spool is built, capture is not), the Workspace layout, and the new build dependencies; remove any statement that the spool is planned
    - Run every example command that was added or changed and confirm its output and exit status; fix any README text that is already wrong and say so
    - _Requirements: 2.17, 9.1, 9.9_
  - [x] 15.5 Sync `design.md` to the code as built
    - Update names, structure, and techniques that differ (the `flush_for_test` gate, the harness files, the dependency list), keep requirements.md untouched, re-read Requirement 11 and confirm each criterion names a test that exists, and confirm every row of the "Requirements coverage" table names an existing test
    - _Requirements: 11.8_
  - [x] 15.6 Update the spec status
    - `.kiro/steering/project/spec-execution.md`: set the spool line of Current State to complete, with the number of checked tasks and the CI statement, and update "Last updated"; mirror it in the `README.md` status table in the same change
    - In `.kiro/specs/mitm-logger-foundation/tasks.md`, check A8 (A6 and A7 were checked in task 4) and confirm the foundation line of Current State is still true
    - Change the status blocks under `docs/` that name the spool spec to the same state in the same change, as `docs-upkeep.md` requires
    - _Requirements: 11.8_
  - [x] 15.7 Update the concept documents under `docs/`
    - Move each section of `docs/spooling.md`, `docs/record-format.md`, `docs/configuration.md`, `docs/architecture.md`, and `docs/README.md` that this spec builds from Designed, not built to Built, rewrite it from the code, and keep the "How a Consumer knows a journal is final" section of `docs/spooling.md` equal to `journal.rs` (the finality rule, the rename race guidance, the logrotate example, the example journal)
    - Run each example command that was added or changed in a scratch directory under `tmp/<slug>/`, including a `run` with a Spool path that receives SIGHUP and SIGTERM, and confirm that SIGHUP creates a newer Journal_File; run the logrotate example of `docs/spooling.md` against the built binary and drop its "not tested" note only when it works; keep the status blocks equal to Current State of `spec-execution.md`, as `docs-upkeep.md` requires
    - _Requirements: 9.19_

- [x] 16. Final checkpoint - spec complete
  - Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo xtask check`, and confirm a passing CI run on all four runners
  - Confirm every task above is checked except the optional ones, the PR checklist of `.github/pull_request_template.md` is complete, and the amendments A6 to A8 of the foundation spec are checked
  - Ensure all tests pass, ask the user if questions arise.

## Amendments

- [x] A1. Delete every Landing_Manifest at startup, whatever the collection result
  - [x] A1.1 Change `crates/mitm-spool/src/startup.rs` so that a Landing_Manifest whose collection failed (read error, or a delete error on a file it names) is logged and then deleted with every other Staging_File, instead of being kept for the next startup; a Spool_Writer never retries, and a lost Batch is a gap that the Consumer detects
    - Replace the unit test `a_manifest_whose_collection_failed_is_kept_for_the_next_start` with one that checks the manifest is deleted and the failure is logged; update every property or example test that expects the manifest to be kept
    - Update `design.md` (startup step 7 and the deviation note), `docs/spooling.md`, and the README where they describe a kept manifest
    - _Requirements: 1.14 (Requirement 2 criterion 14), 9.13_
- [x] A2. Process-level Journal_Line test through a test-only hook
  - [x] A2.1 Add a test-only way for the `mitm-logger` process tests to make the running binary land one synthetic Batch_File (a hook that exists only when the `test-support` feature of `mitm-spool` is enabled for the test build, and is absent from the release binary), then extend `crates/mitm-logger/tests/spool_run.rs` to check that later Journal_Lines still reach a renamed Journal_File and that the first Journal_File receives nothing after SIGHUP
    - Do not change production behaviour or the default feature set; check the release build does not contain the hook
    - Update `design.md` and `docs/development.md` where they describe this test, and remove the "not covered" note from the module comment of `spool_run.rs`
    - _Requirements: 9.9, 11.10_
- [x] A3. Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo xtask check`
- [x] A4. Give `mitm-logger` a minimal lib target
  - [x] A4.1 Add a minimal `src/lib.rs` to `crates/mitm-logger` (a lib target holding only what the self dev-dependency needs, with the binary unchanged in behaviour) so that cargo no longer warns "ignoring invalid dependency 'mitm-logger' which is missing a lib target"; keep the `test-support` hook absent from default and release builds, keep every layering rule of `cargo xtask check` passing, and update `design.md`, `crate-map.md`, and `docs/architecture.md` where they describe the crate
    - _Requirements: 11.10_
  - [x] A4.2 Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo xtask check`, and confirm the warning is gone

## Notes

- Tasks within one wave of the dependency graph below do not depend on each other. Execute waves in order.
- Tasks that write to the same file sit in different waves: `mitm-ports/src/lib.rs` (1.1, 2.1), `mem_fs.rs` (2.3, 2.4), `tests/prop_layout.rs` (5.4, 5.5), `tests/prop_identifiers.rs` (5.6, 11.1), `tests/prop_staging.rs` (11.3, 11.4), `tests/prop_failures.rs` (11.5, 11.6), `tests/prop_time_buckets.rs` (11.7, 11.8), `tests/prop_batching.rs` (11.9 to 11.13), `tests/prop_yaml.rs` (6.6, 11.15), `tests/prop_crash.rs` (11.17, 11.18), `tests/prop_journal.rs` (11.20, 11.21, 11.23), and the `mitm-logger` files `config.rs`, `cli.rs`, `commands.rs`, `shutdown.rs`, and `main.rs` (13.1, 13.2).
- Checkpoints 4, 7, 9, 12, 14, and 16 are leaf tasks that run the CI command set. They never edit code except to fix a failure they report.
- Tasks marked with `*` are optional tests beyond the design. Every property, example, strict-reader, escape-table, reference-Element, adapter, double, binary, and real-kill task is required.
- Foundation amendments: the foundation `tasks.md` gains A6 (Port additions and host types, executed by tasks 1 and 2), A7 (the `mitm-record` dependency and the `xtask` change, executed by task 3.1), and A8 (spool settings and SIGHUP, executed by tasks 13.1 and 13.2) as new unchecked tasks. They are checked at checkpoint 4 and task 15.6, and no checked foundation task is edited.
- Property 21 is withdrawn in the design and has no task. Requirement 5 criterion 8 is withdrawn.
- Requirement 2 criterion 8 (no consumption state) is verified by review of the public API in task 15.5. Requirement 7 criterion 6 is covered by Properties 23 and 26 plus the same review.
- A filesystem that does not support no-replace rename makes every landing fail through the ordinary failure path. The design does not add a probe or a fallback, so none is built.
- The first-run zstd link check on all four runners is the CI run of checkpoint 12, because only CI has the four targets.

## Task Dependency Graph

```json
{
  "waves": [
    { "id": 0, "tasks": ["1.1"] },
    { "id": 1, "tasks": ["1.2", "2.1"] },
    { "id": 2, "tasks": ["2.2", "2.3", "3.1"] },
    { "id": 3, "tasks": ["2.4", "2.6", "3.2"] },
    { "id": 4, "tasks": ["2.5", "2.7", "3.3"] },
    { "id": 5, "tasks": ["3.4"] },
    { "id": 6, "tasks": ["3.5"] },
    { "id": 7, "tasks": ["3.6"] },
    { "id": 8, "tasks": ["4"] },
    { "id": 9, "tasks": ["5.1"] },
    { "id": 10, "tasks": ["5.2", "5.3", "5.7"] },
    { "id": 11, "tasks": ["5.4", "5.6", "5.8", "6.1"] },
    { "id": 12, "tasks": ["5.5", "6.2", "6.3", "6.4"] },
    { "id": 13, "tasks": ["6.5", "6.6", "6.7"] },
    { "id": 14, "tasks": ["7"] },
    { "id": 15, "tasks": ["8.1"] },
    { "id": 16, "tasks": ["8.2"] },
    { "id": 17, "tasks": ["8.3", "8.5", "8.6"] },
    { "id": 18, "tasks": ["8.4"] },
    { "id": 19, "tasks": ["8.7"] },
    { "id": 20, "tasks": ["8.8"] },
    { "id": 21, "tasks": ["9"] },
    { "id": 22, "tasks": ["10.1", "10.2", "10.3", "10.4", "11.1", "11.2", "11.3", "11.5", "11.7", "11.9", "11.14", "11.15", "11.16", "11.17", "11.19", "11.20"] },
    { "id": 23, "tasks": ["11.4", "11.6", "11.8", "11.10", "11.18", "11.21", "11.22"] },
    { "id": 24, "tasks": ["11.11"] },
    { "id": 25, "tasks": ["11.12", "11.23"] },
    { "id": 26, "tasks": ["11.13"] },
    { "id": 27, "tasks": ["12"] },
    { "id": 28, "tasks": ["13.1"] },
    { "id": 29, "tasks": ["13.2"] },
    { "id": 30, "tasks": ["13.3", "13.4", "13.5"] },
    { "id": 31, "tasks": ["14"] },
    { "id": 32, "tasks": ["15.1", "15.2", "15.3"] },
    { "id": 33, "tasks": ["15.4", "15.7"] },
    { "id": 34, "tasks": ["15.5"] },
    { "id": 35, "tasks": ["15.6"] },
    { "id": 36, "tasks": ["16"] }
  ]
}
```
