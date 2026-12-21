# Design Document: MITM Logger Spool

## Overview

The spool spec delivers the on-disk handoff between MITM_Logger and a Consumer. It contains the directory layout and identifiers, the staging and finalize protocol, Time_Buckets and sealing, batching, the YAML Batch_File format and its schema, zstd compression, Payload_Files and Spill_Files, the Landing_Manifest and Journal_Files, the startup cleanup, and the flush sequence that keeps the Ready_Area valid after an abrupt kill or a power loss.

Two Domain_Core crates carry it:

- `mitm-record` defines every Record type and the functions that render Record_Identifiers and timestamps. It depends on `bytes` and on `mitm-ports`, which owns `NormalizedHost`, so `mitm-spool` and `mitm-capture` share it without depending on each other.
- `mitm-spool` implements the Spool_Writer against the `FileSystem` and `Clock` Ports of `mitm-ports`.

No socket is involved. This spec is built and tested with synthetic Records on `MemFs` and `FakeClock`, plus one real-process crash test in the binary crate. The http-capture spec is the first to feed real Records through it.

### Key decisions

| Decision | Choice | Reason |
|---|---|---|
| Record ownership | `mitm-record` holds the Record enum, one struct per Element kind, `Payload`, `Text`, the identifier types, and the identifier and timestamp rendering. | Requirement 1 criterion 16 of the foundation spec. The capture specs construct Records; the spool renders and stores them. |
| Who forms identifiers | A Record carries the components (Capture_Time, generated ids, sequence number, kind). `mitm-record::record_identifier` renders the Record_Identifier, and the Spool_Writer calls it. Generated ids come from one `IdGenerator` (run id and counter) that the binary creates and shares. | Requirement 1 criteria 11 to 17 assign forming the identifier to the Spool_Writer, while the components are capture data. One generator keeps every generated id unique within a run. |
| Run id source | The binary reads 16 bytes from `/dev/urandom` with `std::fs` and passes a `RunId` to the Domain_Core. | Works on Linux and macOS and adds no dependency. The Domain_Core never reads process state. |
| Concurrency | A `SpoolHandle` (cloneable, unbounded `tokio::sync::mpsc` sender) feeds a dispatcher task. The dispatcher routes each Record to one task per Batch_Key. A separate journal task owns every Journal_File and Landing_Manifest write. | The relay never waits for the spool (Requirement 3 criterion 17 of the relay spec). One task per Batch_Key gives the per-key rename order of Requirement 4 criterion 7, and Batch_Keys do not queue behind each other, which the 1-second bound of Requirement 4 criterion 9 needs. One journal task gives Requirement 9 criterion 4. |
| Age limit | Each Batch_Key task waits with `Clock::sleep` until its open Batch's age deadline, measured with `Clock::monotonic`. | `Clock::sleep` is the Port's timed wait, so the Domain_Core needs no `tokio::time` and no external driver (Requirement 4 criterion 3). |
| YAML emission | A first-party emitter in `mitm-spool::yaml`: a `Node` tree and a block-style writer that applies Requirement 5 criteria 1 to 5 exactly. | Requirement 2 criterion 5 of the foundation spec. |
| YAML test parsers (tests only) | Two independent YAML 1.2 readers. The first is `saphyr` (with `saphyr-parser`), safe Rust and a `[dev-dependencies]` entry of `mitm-spool` only, which resolves plain scalars with the YAML 1.2 core schema. The second is a small strict reader written in `tests/support/yaml12_strict.rs`, with no dependency, that accepts exactly the YAML 1.2 subset the Spool_Writer emits and rejects everything else. No YAML 1.1 parser and no libyaml binding is used. | Requirement 5 criterion 7 and Requirement 11 criterion 2 need two independent YAML 1.2 readers. The maintainer decided against a second third-party parser (`ayaml`): the strict reader shares no code with `saphyr` and, because it rejects anything outside the subset, it also checks the emitter's discipline. The Batch_File is YAML 1.2 and YAML 1.1 compatibility is not a goal. See Decisions. |
| Compression | `zstd` (an allowed purpose) through `zstd::stream::raw::Encoder`, with `WindowLog` 23 (8 MiB), no dictionary, one frame per Batch_File, and a flush after every Element. | Requirement 6. The per-Element flush emits every input byte to the Tmp_Area file, so no Element stays in memory once written (Requirement 4 criterion 14). It costs some ratio. |
| Moves into the Ready_Area | A new Port method `rename_no_replace`, implemented in `mitm-fs` with `renameat2(RENAME_NOREPLACE)` on Linux and `renamex_np(RENAME_EXCL)` on macOS through the `libc` crate. | Requirement 2 criterion 2 requires a no-replace rename, and both platforms provide an atomic one. `libc` falls under "file-system primitives for no-replace rename and durable flush" (Requirement 2 criterion 3 of the foundation spec). |
| Advisory lock | A new Port method `try_lock_exclusive`, implemented in `mitm-fs` with `std::fs::File::try_lock` (non-blocking, exclusive) on the lock file `lock` directly under the Spool path. | Requirement 2 criterion 15. `File::try_lock` is stable since Rust 1.89, and the maintainer raised the Workspace `rust-version` to 1.100, so the standard library serves and no `libc` call or `unsafe` is needed for the lock. |
| Non-recursive directory creation | A new Port method `create_dir` (one level, fails with `NotFound` when the parent is missing and with `AlreadyExists` when the path exists). | Requirement 2 criterion 11 forbids creating directories above the Spool path, and Requirement 10 criterion 6 needs to know exactly which directories a landing created. `create_dir_all` gives neither. |
| Flush on macOS | `RealFile::sync_all` and `sync_dir` keep using `std`'s `sync_all`, which issues `fcntl(F_FULLFSYNC)` on Apple targets (rust-lang/rust#55920). | Requirement 10 criterion 5 asks for a full sync where a plain flush does not reach the device. `std` already does it. |
| Sealing | No separate sealing check. The 1-second reselection rule of Requirement 3 criterion 4, plus the 4-second call bound in Requirement 3 criterion 5's condition, keep every call within 5 seconds of its bucket's end. | See "Time_Buckets and sealing". The proof is short and a property test checks it. |
| Journal finality | The journal task holds the one open handle of the newest Journal_File and never reopens a file by path. It appends only to the newest Journal_File it created, and it creates a replacement only after it has dropped the handle of the old file. A Consumer treats a Journal_File as final exactly when a Journal_File with a later 26-character timestamp exists, and never treats the newest as final. | Requirement 9 criterion 19. Holding the handle means a file that an external tool renamed keeps receiving lines until SIGHUP, so a rename alone never means final. Closing the old handle before creating the replacement means that a later-named file proves the writer has handled the rotation or SIGHUP and will not append to the older file again. |
| Landing_Manifest as the record of moves | Every path that a Batch moves into the Ready_Area (Payload_Files and the Batch_File) is appended to the Batch's Landing_Manifest before its rename. Failure cleanup and startup collection both read this list. | Requirements 8 criterion 7, 9 criteria 11 to 13. One list serves all three. |

### Assumptions

- `FileMeta` gains a `dev: u64` field (the device id, from `st_dev`), used only for the same-filesystem check of Requirement 2 criterion 12. `MemFs` reports a configurable device per path prefix.
- The capture specs decide whether a payload is inline or spilled, because only they see the bytes arrive. They create Spill_Files through the Spool_Writer's `SpillFile` API, so the Spool_Writer owns the Spill_File name grammar, mode, and placement, and it treats every spilled payload the same way.
- A Record's Normalized_Host arrives already computed in its envelope, as the `mitm_ports::NormalizedHost` that the relay's tap carried. Parsing URLs belongs to the capture specs. The Spool_Writer never builds a host. It handles every value the type can hold, and the type holds arbitrary bytes: IPv4 and IPv6 literals (an IPv6 literal always carries its brackets, so it is not a Plain_DNS_Name and is escaped), names with "_", "%", or non-ASCII bytes, bytes that are not valid UTF-8, control characters, the empty host, and hosts of any length. The Host_Directory encoding below works on bytes, so it covers every value the type can hold, and the `host` key stores any such value without loss (see the `host` row of the key table). A host that the relay would not accept as a Target (the empty host) is still carried and written if a Record holds it, because the spool never judges a host.
- The Batch_Byte_Limit counts the uncompressed bytes of the Elements written so far, as a running sum.
- Batch_Open_Time is the `Clock::now` reading taken when the first Element is appended. It is raised to the previous Batch_Open_Time of the same Batch_Key when the reading is earlier, as the glossary defines.
- The binary registers a Graceful_Shutdown hook that calls `SpoolHandle::shutdown` (`shutdown.register("spool", ...)` in `commands::run`), and maps SIGHUP to `SpoolHandle::rotate_journal`. The hook registry of foundation's `shutdown` module (`Shutdown::register`) is in use, and its `#[expect(dead_code)]` attributes are gone. `Signal` and `OsSignals` cover SIGINT and SIGTERM only, so SIGHUP has its own source in the same module: the `HangupSource` trait and `OsHangups`, which `run` selects on next to the shutdown future. A SIGHUP never starts a shutdown, and with no Spool it is logged at `debug` and ignored.
- The binary reads the run id through a closure that `run` takes as `read_run_id` (the real one reads 16 bytes of `/dev/urandom`), and only when a Spool path is configured, so a run without a Spool never touches `/dev/urandom`. `Settings.spool` is an `Option<SpoolConfig>`, built by `Settings::from_sources` from `SpoolOverrides` (flags) and the `[spool]` section of the Config_File, and checked by `SpoolConfig::validate`.
- On startup, the spool starts after the CA load and before any listener. The relay spec adds the listeners after it.

### Amendments to completed specs

The foundation spec is complete. Besides the Port additions below, the spool tasks.md records these as foundation amendments (spec-execution steering, "Specs That Are Expected to Evolve"), and no criterion of a completed spec changes:

| Spec | Change | Reason |
|---|---|---|
| foundation, `xtask` | In `xtask/src/graph.rs`, `RECORD_ALLOWED_DEPS` (check `record-dependencies`, currently `bytes` only) gains `mitm-ports`. The test fixtures in that file and the layering unit tests change with it, and a new test shows that `mitm-record` depending on `mitm-spool`, `mitm-capture`, or an Adapter is still reported. | `mitm-record` carries `NormalizedHost`, which the relay design defines once in `mitm-ports`. Requirement 1 criterion 16 of the foundation spec allows the Ports crate dependency. |
| foundation, `mitm-ports` | `target.rs` with `NormalizedHost`, `HostError`, and `is_plain_dns_name`, as the relay design specifies. The relay and spool tasks may run in either order, so the first one that needs it creates the module. | One definition of the host type for the Interceptor, the tap, the Capture_Engine, and the Spool_Writer. |
| foundation, `xtask` | The `record-dependencies` check also allows `proptest` for `mitm-record` in `[dev-dependencies]` only (`RECORD_ALLOWED_DEV_DEPS` in `xtask/src/graph.rs`); normal and build dependencies stay limited to `bytes` and `mitm-ports`. `check_graph` takes a second graph of dev-only dependencies, built from the `dep_kinds` of `cargo metadata`. A unit test shows that `proptest` as a normal dependency, and any other dev dependency, is still reported. | The spool tasks require property tests of `mitm-record` (task 3.6, Property 3), which need `proptest`. Dev-only use keeps `proptest` out of the shipped crate and the Record model dependency-free at run time. |
| foundation, `mitm-ports`, `mitm-fs`, `mitm-testkit` | The `FileSystem` Port gains `create_dir`, `rename_no_replace`, `read_dir`, `try_lock_exclusive`, and the `Lock` type, and `FileMeta` gains `dev`. `mitm-fs` implements them. `MemFs` gains them, `freeze_after`, `crash_image`, `on_call`, device ids, `lock_held_elsewhere`, and `entries`. | Requirements 2.2, 2.11 to 2.15, and 10.5 to 10.8 of this spec need operations that the foundation Port does not have. The foundation tasks.md records them as amendments A6 and A7. |
| foundation, `crate-map.md` | The `mitm-record` note allows the Ports crate dependency. Already made with this design. | Keeps the steering equal to the `xtask` check. |

## Architecture

```mermaid
flowchart TD
    BIN[mitm-logger binary<br/>settings, run id, pid,<br/>shutdown hook, SIGHUP]
    subgraph Domain_Core
        REC[mitm-record<br/>Record types, identifiers]
        SPL[mitm-spool<br/>Spool_Writer, YAML emitter]
        PORTS[mitm-ports<br/>FileSystem, Clock]
    end
    subgraph Adapters
        FS[mitm-fs<br/>RealFileSystem]
        CLK[mitm-clock<br/>SystemClock]
    end
    TK[mitm-testkit<br/>MemFs, FakeClock<br/>dev only]
    CAP[mitm-capture<br/>http-capture spec]

    BIN --> SPL
    BIN --> FS
    BIN --> CLK
    SPL --> REC
    REC --> PORTS
    SPL --> PORTS
    CAP -.-> REC
    FS --> PORTS
    CLK --> PORTS
    TK --> PORTS
```

`mitm-capture` depends on `mitm-record` from the http-capture spec onward, and never on `mitm-spool`. The `spool-capture-edge` check of `xtask` already enforces the first, and the `record-dependencies` check (after the change in "Amendments to completed specs") holds `mitm-record` to `bytes` and `mitm-ports`, plus `proptest` in `[dev-dependencies]` only.

### Runtime structure

```mermaid
flowchart LR
    C[capture tasks] -->|SpoolHandle::append| D[dispatcher task]
    D -->|per Batch_Key channel| K1[Batch_Key task<br/>api.example.com http]
    D --> K2[Batch_Key task<br/>ws connection X]
    D --> K3[...]
    K1 -->|manifest lines,<br/>Journal_Lines| J[journal task]
    K2 --> J
    K3 --> J
    K1 -->|create_new, write_all,<br/>sync_all, create_dir,<br/>rename_no_replace, sync_dir| FS[(FileSystem Port)]
    J -->|create_new, write_all| FS
```

- The dispatcher owns the map from Batch_Key to task. It starts a task on the first Record of a key. A per-connection key's task ends after its close Record's Batch has landed. A per-host task lives until shutdown.
- A Batch_Key task owns at most one open Batch (Requirement 4 criterion 1). It loops on `select!` over its channel and `Clock::sleep(deadline)`, so it appends Elements and finalizes on the age limit. It finishes each landing before it handles the next Record, which gives the per-key order of Requirement 4 criterion 7.
- The journal task receives `Manifest { batch, path }`, `Journal { batch, path }`, `DropManifest { batch }`, `Rotate` (SIGHUP), and `Shutdown` messages, each with a reply channel except `Rotate`. `Rotate` and `Shutdown` run the close step of "Journal task" below. It writes them in arrival order. A Batch_Key task awaits the reply to a manifest line before it issues the rename that line protects (Requirement 9 criterion 12). It sends the Journal_Line message only after the rename and the directory flushes. It does not wait for the journal task beyond that reply, so the journal never delays a later rename of another key (Requirement 9 criterion 10).
- Run-wide state shared by the tasks: the `IdGenerator`, the latest Finalize_Time (a `Mutex<SystemTime>`), and the configuration.

Domain_Core crates may use the `rt`, `sync`, and `macros` features of `tokio` (foundation design, Dependency rules), which cover `tokio::spawn`, `mpsc`, `oneshot`, `Mutex`, and `select!`. The Ports become `Clone + 'static` bounds on the generic parameters, which `MemFs`, `FakeClock`, `RealFileSystem`, and `SystemClock` already meet.

### Crate layout

```text
crates/mitm-record/src/
  lib.rs           module declarations and `pub use mitm_ports::NormalizedHost` (no host.rs: the
                   type is defined once, in `mitm-ports`); every other item is used through its
                   module path (`mitm_record::ids::IdGenerator`, `mitm_record::record::Record`)
  ids.rs           RunId, GeneratedId, IdGenerator, render_sequence, SpoolTimestamp (26-character
                   form), CivilTime, TimestampError
  text.rs          Text (UTF-8 string or base64 bytes), Field (name and value)
  payload.rs       Payload (Utf8, Base64, Spilled), SpillId, PayloadTag
  http.rs          HttpExchange, InterimResponse, BodyState, HttpProtocol
  ws.rs            WsOpen, WsMessage, WsClose, CloseFrame
  sse.rs           SseOpen, SseEvent, SseClose
  session.rs       SessionOpen, SessionSettings, SessionGoaway, SessionSwitch, SessionClose
  record.rs        Record, RecordKind, BatchKey, SessionBatching, record_identifier, batch_key

crates/mitm-spool/src/
  lib.rs           module declarations and re-exports: SpoolHandle, SpoolWriter, SpillFile,
                   SpoolConfig, RawSpoolSettings, SessionBatching, SpoolSettingError, and the
                   layout helpers host_dir_name, host_dir_name_bytes, parse_ready_path
  config.rs        SpoolConfig, RawSpoolSettings, SpoolSettingError, validate, the default and
                   limit constants (the SessionBatching enum is defined in `mitm-record` and
                   re-exported here)
  layout.rs        host directory encoding, Time_Bucket and Payload_File paths, file names,
                   Staging_File name grammar (`StagingKind`, `staging_name`, `is_staging_name`),
                   path parsing for manifest collection (`parse_ready_path`)
  yaml/mod.rs      Node, write_document
  yaml/scalar.rs   double-quoted escaping, plain key and integer rules
  element.rs       Record -> Node (`to_node`, with a `PayloadContext`), the schema of "Element
                   schema, version 1", and the base64 encoder and decoder
  compress.rs      FrameWriter: WindowLog, per-Element flush, finish
  batch.rs         OpenBatch, append, finalize triggers (`Trigger`), `BatchLimits`
  landing.rs       Finalize_Time selection (`FinalizeTimes`), directory creation, rename
                   retries, flushes, the one failure path (`fail_batch`)
  spill.rs         SpillFile, Payload_File move (`move_payloads`)
  journal.rs       journal task, Journal_File naming and rotation, Landing_Manifest files
  startup.rs       Spool bootstrap, lock, same-filesystem check, collection, sweep
  task.rs          SpoolHandle, SpoolWriter, dispatcher and Batch_Key tasks, shutdown
  error.rs         StartupError, BatchCause, BatchFailure (logged, never returned to callers)
crates/mitm-fs/src/
  lib.rs           RealFileSystem (`#![deny(unsafe_code)]`)
  rename.rs        the only module with `unsafe`: `renameat2` and `renamex_np` through `libc`
crates/mitm-spool/tests/
  support/         mod.rs, records.rs (synthetic Records and generators), workload.rs,
                   yaml12_saphyr.rs and yaml12_strict.rs (the two readers), decode.rs (tree to
                   Record), crash.rs (crash image sweeps), journal_reader.rs (Consumer rule),
                   log_capture.rs
  fixtures/reference-elements.yaml
  prop_*.rs, examples_*.rs, reference_elements.rs
  yaml12_strict.rs, yaml12_saphyr_smoke.rs, decode.rs, escape_table.rs, harness_smoke.rs
crates/mitm-record/tests/    identifiers.rs, prop_timestamp.rs
```

### Dependency rules

- `mitm-record`: `bytes` and `mitm-ports` (for `NormalizedHost`, which the relay design defines in `mitm-ports/src/target.rs`; Requirement 1 criterion 16 of the foundation spec permits the Ports crate dependency). `mitm-record` does not use the Port traits. It re-exports `NormalizedHost` and uses `is_plain_dns_name` only through the spool. The `record-dependencies` check of `xtask` currently allows `bytes` only, so it needs the changes in "Amendments to completed specs" (`mitm-ports` as a dependency, and `proptest` as a dev-dependency only).
- `mitm-spool` `[dependencies]`: `mitm-record`, `mitm-ports`, `tokio` (`rt`, `sync`, `macros`), `zstd`, and `tracing` (structured logging, an allowed purpose; it does no I/O by itself). It does not depend on `bytes` directly: `mitm-record` owns the `Bytes` types and `mitm-spool` reads them through the Record types. `[dev-dependencies]`: `mitm-testkit`, `proptest`, `saphyr`, `tracing-subscriber` (with a test-only in-memory writer for log assertions in `tests/support/log_capture.rs`, because the binary crate's `CaptureWriter` is `#[cfg(test)]` and private to `mitm-logger`), `tokio` with the added `rt-multi-thread` feature (for `examples_runtime.rs`), and `mitm-spool` itself with `features = ["test-support"]`, written as `mitm-spool = { workspace = true, features = ["test-support"] }`. `cargo xtask check` accepts that self-edge, so the `#[doc(hidden)]` fallback of the first draft was not needed. Base64 is encoded and decoded by two small functions in `element.rs` (`base64_encode`, `base64_decode`), so no base64 crate is added.
- The binary crate `mitm-logger` depends on `mitm-spool` and `mitm-record` (for `IdGenerator` and `RunId`), has a `test-support` feature (default off, enabled only by a self dev-dependency) that compiles the test hook of `src/test_hook.rs`, has an empty `src/lib.rs` so that the self dev-dependency names a package with a library target (cargo warns otherwise), and uses `tempfile` as a dev-dependency for `spool_crash.rs`, `spool_run.rs`, and `spool_settings.rs`.
- `mitm-fs` adds `libc` for `renameat2` and `renamex_np`, because the standard library has no no-replace rename (`std::fs::rename` replaces an existing target). The advisory lock uses `std::fs::File::try_lock` and needs no `libc`. `mitm-fs` is an Adapter, so the unsafe FFI calls stay outside the Domain_Core. Each call has a `// SAFETY:` comment.
- New entries in the root `[workspace.dependencies]`: `zstd = { version = "0.14", default-features = false }`, `libc = "0.2"`, and `saphyr = "0.4.1"`, as pinned by the tasks that added them. The stable cargo's unused-dependency lints (Rust 1.100, foundation amendment A5) fail `clippy -D warnings` for a dependency that no code uses, so no dependency is declared in a manifest or in `[workspace.dependencies]` before the task whose code uses it: `bytes` and `proptest` join `mitm-ports` with `target.rs`, `mitm-ports` joins `mitm-record` with its first use of `NormalizedHost`, `libc` joins `mitm-fs` with the no-replace rename, `zstd` joins `mitm-spool` with `FrameWriter`, and `saphyr` joins `mitm-spool` as a dev-dependency with its test reader. The task that adds each one runs `cargo tree` and checks for Denied_Crates, as `dependency-policy.md` requires.
- `mitm-fs` has `#![forbid(unsafe_code)]` today. The task that adds the FFI calls changes it to `#![deny(unsafe_code)]` and puts the calls in one module (`rename.rs`) that carries `#![allow(unsafe_code)]`, so every other line of the crate and of every other crate stays free of `unsafe`. `mitm-record` and `mitm-spool` declare `#![forbid(unsafe_code)]`. `zstd` builds the reference C library through `zstd-sys` and links it statically, so the link check of Requirement 1 criterion 9 of the foundation spec still passes. A task confirms that on all four runners.

## Components and Interfaces

### Port additions in `mitm-ports`

```rust
pub struct FileMeta {
    pub kind: FileKind,
    pub mode: u32,
    pub len: u64,
    /// Device id of the filesystem that holds the entry (`st_dev`).
    pub dev: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: std::ffi::OsString,
    pub kind: FileKind,
}

pub trait FileSystem: Send + Sync {
    type File: WritableFile;
    /// A held advisory lock. Dropping it releases the lock.
    type Lock: Send + 'static;

    // existing: create_dir_all, create_new, read, metadata, link_no_replace,
    // remove_file, sync_dir

    /// Create one directory with `mode`. `AlreadyExists` when the path exists (of any
    /// kind), `NotFound` when the parent is missing. The mode is set explicitly after
    /// creation, so the umask does not clear bits.
    fn create_dir(&self, path: &Path, mode: u32) -> impl Future<Output = io::Result<()>> + Send;

    /// Atomically give `from` the name `to` and remove the name `from`. `AlreadyExists`
    /// when `to` exists, which is left unchanged. `NotFound` when `from` or the parent of
    /// `to` is missing. `CrossesDevices` when the two are on different filesystems.
    fn rename_no_replace(&self, from: &Path, to: &Path) -> impl Future<Output = io::Result<()>> + Send;

    /// The names in one directory, in no particular order. `Ok(None)` when the path does
    /// not exist. The spool calls it on the Tmp_Area and the Journal_Directory only.
    fn read_dir(&self, path: &Path) -> impl Future<Output = io::Result<Option<Vec<DirEntry>>>> + Send;

    /// Open or create `path` with `mode` and try to take an exclusive advisory lock on it
    /// without waiting. `Ok(None)` when another holder has it. Creating the file is the
    /// only change made, and only when it is missing.
    fn try_lock_exclusive(&self, path: &Path, mode: u32) -> impl Future<Output = io::Result<Option<Self::Lock>>> + Send;
}
```

`link_no_replace` stays for `mitm-ca`. The CA rollback depends on the link and the unlink being separate steps, while a spool move must be one atomic step.

`MemFs` gains the four methods with the same error kinds. Its `Op` enum gains `CreateDir`, `RenameNoReplace`, `ReadDir`, and `TryLockExclusive`, so `fail_on` and the call log name them, and `Call::to` also holds the destination of `RenameNoReplace`. It also gains test helpers that log no call:

| Helper | Purpose |
|---|---|
| `set_device(prefix, dev)` | Entries under `prefix` report `dev`. The default device is 1. |
| `on_call(hook)` | Runs `hook(&Call)` before each call. Tests use it to advance a `FakeClock` (call latency) or to remove a directory between two calls (a Consumer race). |
| `freeze_after(n)` | After `n` more calls, every call fails with `Other` and changes nothing. This models an abrupt kill at that point: whatever the writer does next has no effect. |
| `crash_image(CrashKind)` | Returns a new `MemFs` holding the current tree. `Process` keeps everything, the same as a killed process on a running host. `PowerLoss` keeps only durable state: file bytes up to the length at their last `sync_all`, and directory entries whose creation, rename, or removal was followed by a `sync_dir` of their parent. Everything else is reverted. |
| `lock_held_elsewhere(path)` | Makes `try_lock_exclusive` on `path` return `Ok(None)`, as when another process holds it. |
| `entries(prefix)` | Lists every path under `prefix`, for tree-wide assertions. |
| `calls()`, `ops()`, `contents(path)`, `mode(path)`, `exists(path)` | Read the call log, the file bytes, the mode, and presence. |

`Op` also names the two `WritableFile` calls (`Write`, `SyncAll`), so `fail_on(Op::Write, n)` and `fail_on(Op::SyncAll, n)` inject failures into a Batch_File or a Journal_File.

The power-loss model is conservative. A real filesystem may keep more, but it never keeps less than what was synced, and the invariants of Requirement 10 criterion 8 only rely on synced state.

### `mitm-record`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RunId(u128);                       // rendered as 32 lowercase hex digits

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GeneratedId { run: RunId, counter: u64 } // "<32 hex>-<16 hex>", Requirement 1.16

#[derive(Debug)]
pub struct IdGenerator { run: RunId, next: AtomicU64 }
impl IdGenerator {
    pub fn new(run: RunId) -> Self;
    pub fn next(&self) -> GeneratedId;        // counter starts at 0, never repeats in a run
}

/// UTC time with nanoseconds, rendered as `YYYYMMDDTHHMMSS.NNNNNNNNNZ` (Requirement 1.12).
/// Construction rejects times before 1970 and after 9999-12-31T23:59:59.999999999Z.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SpoolTimestamp { secs: u64, nanos: u32 }

/// Not defined here. `pub use mitm_ports::NormalizedHost;` in `lib.rs`, so the Interceptor, the
/// Capture_Engine, and the Spool_Writer all use the one definition, which holds arbitrary bytes
/// (relay design, "Host and target types"). `Eq` and `Hash` make it a `BatchKey` component.

/// A captured byte string that is not a payload (Requirement 5.12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Text { Utf8(String), Bytes(bytes::Bytes) } // Text::from_bytes picks the variant

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field { pub name: Text, pub value: Text }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    /// Valid UTF-8, at most the Inline_Payload_Limit.
    Utf8(String),
    /// Not valid UTF-8, at most the Inline_Payload_Limit.
    Base64(bytes::Bytes),
    /// Larger than the Inline_Payload_Limit. The bytes are in a Spill_File that the
    /// Spool_Writer created; `len` is its length.
    Spilled { spill: SpillId, len: u64 },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Record {
    HttpExchange(HttpExchange), WsOpen(WsOpen), WsMessage(WsMessage), WsClose(WsClose),
    SseOpen(SseOpen), SseEvent(SseEvent), SseClose(SseClose), SessionOpen(SessionOpen),
    SessionSettings(SessionSettings), SessionGoaway(SessionGoaway),
    SessionSwitch(SessionSwitch), SessionClose(SessionClose),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BatchKey {
    Http(NormalizedHost),
    SessionHost(NormalizedHost),
    Session(GeneratedId),
    Ws(GeneratedId),
    Sse(GeneratedId),
}

pub fn record_identifier(record: &Record) -> String;                  // Requirement 1.13, 1.14
pub fn batch_key(record: &Record, mode: SessionBatching) -> BatchKey;  // Requirement 4.1
impl Record {
    pub fn kind(&self) -> RecordKind;
    pub fn host(&self) -> &NormalizedHost;
    pub fn capture_time(&self) -> SpoolTimestamp;
    pub fn sequence(&self) -> Option<u64>;
    pub fn ends_batch_key(&self, mode: SessionBatching) -> bool;       // Requirement 4.4
    pub fn payloads(&self) -> Vec<(PayloadTag, &Payload)>;
}
```

Each struct has exactly the fields of its Element kind in "Element schema, version 1", with `Option` for optional keys. `SessionBatching` lives in `mitm-record` because `batch_key` needs it. `mitm-record` has no I/O and no clock. The timestamp rendering is a pure civil-date conversion (days since 1970 to year, month, day) written in the crate, with no date-time dependency.

### `mitm-spool` public interface

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpoolConfig {
    pub path: PathBuf,
    pub batching: bool,                 // default true (Requirement 4.11)
    pub batch_record_limit: u32,        // 1..=1_000_000, default 1_000
    pub batch_age_limit_secs: u32,      // 1..=3_600, default 60
    pub batch_byte_limit: u64,          // >= 1, default 67_108_864
    pub inline_payload_limit: u64,      // >= 0, default 1_048_576
    pub compression: bool,              // default false (Requirement 6.4)
    pub session_batching: SessionBatching, // PerHost (default) or PerSession
    pub journal_rotation: bool,         // default true (Requirement 9.8)
}

/// Settings as the binary parsed them, before any range check. The integers are `i64`, so a
/// negative value reaches `validate` and is reported with its value, and the Session batching
/// mode is the string the user wrote. `RawSpoolSettings::with_defaults(path)` holds the
/// defaults of every other setting.
pub struct RawSpoolSettings {
    pub path: PathBuf,
    pub batching: bool,
    pub batch_record_limit: i64,
    pub batch_age_limit_secs: i64,
    pub batch_byte_limit: i64,
    pub inline_payload_limit: i64,
    pub compression: bool,
    pub session_batching: String,
    pub journal_rotation: bool,
}

/// Names the setting (its Config_File key), the offending value, and the reason.
pub struct SpoolSettingError { /* setting, value, reason */ }

impl SpoolConfig {
    /// Checks the ranges of Requirement 4 criteria 12 and 15, whether or not batching is
    /// enabled. Raw values arrive as parsed integers and strings from the binary.
    pub fn validate(raw: &RawSpoolSettings) -> Result<SpoolConfig, SpoolSettingError>;
}

/// Generic over the filesystem Port, because `create_spill` hands out a `SpillFile<F>`.
pub struct SpoolHandle<F: FileSystem> {
    /* mpsc::UnboundedSender<Command>, Arc<F>, Arc<PathBuf> (the Spool path), Arc<IdGenerator> */
}
impl<F: FileSystem> Clone for SpoolHandle<F> { /* clones the sender and the Arcs */ }

impl<F: FileSystem> SpoolHandle<F> {
    /// Never waits for I/O. A failure later in the pipeline is logged under
    /// Requirement 2 criterion 4, and nothing is returned to the caller. A writer that has
    /// stopped makes the Record be logged (`error`, with its Record_Identifier) and dropped.
    pub fn append(&self, record: Record);
    /// Create a Spill_File in the Tmp_Area (mode 0600) for one payload.
    pub async fn create_spill(&self) -> io::Result<SpillFile<F>>;
    pub fn rotate_journal(&self);                      // SIGHUP, Requirement 9.9
    pub async fn shutdown(self);                       // Requirement 4.5, 9.16
}

pub struct SpillFile<F: FileSystem> { /* id, path, length, WritableFile */ }
impl<F: FileSystem> SpillFile<F> {
    pub fn id(&self) -> SpillId;
    pub fn path(&self) -> &Path;
    pub fn len(&self) -> u64;
    pub fn is_empty(&self) -> bool;
    pub async fn write_all(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Close the file and return the Payload for a Record.
    pub async fn finish(self) -> io::Result<Payload>;
    /// Delete the file (capture stopped, Requirement 5 criterion 7 of the http-capture spec).
    pub async fn discard(self);
}

pub struct SpoolWriter;
impl SpoolWriter {
    /// Runs the startup sequence, then spawns the dispatcher and journal tasks.
    /// `Ok(None)` and no file access when `config` is `None` (Requirement 2.17).
    pub async fn start<F, C>(
        fs: Arc<F>, clock: Arc<C>, config: Option<SpoolConfig>, ids: Arc<IdGenerator>, pid: u32,
    ) -> Result<Option<SpoolHandle<F>>, StartupError>
    where
        F: FileSystem + 'static,
        F::File: 'static,
        C: Clock + 'static;
}
```

The Ports are passed as `Arc<F>` and `Arc<C>`, not as `Clone` values, and the bounds are `'static` rather than `Clone + 'static`. The binary builds the two Adapters once and shares them with the CA code.

`append` returns nothing, for the same reason the Passive_Parser API has no `Result`: there is nothing a relaying caller could do with a spool error, and the relay must never wait for one. Tests observe outcomes through the `MemFs` tree, the call log, and a log capture helper in `tests/support/log_capture.rs` (a `tracing-subscriber` fmt subscriber that writes to a shared buffer, installed with `tracing::subscriber::with_default` around a `current_thread` runtime, so the spawned tasks log on the same thread). The crate's own unit tests and the `tests/` directory also use `SpoolHandle::flush_for_test().await`, which waits until every command already sent has been processed: each Record is in the open Batch of its key or its Batch has landed or failed, and the journal task has handled every message sent before the call. The method, and the `Flush` message variants of the dispatcher and Batch_Key tasks behind it, exist only under `#[cfg(any(test, feature = "test-support"))]`. The `test-support` cargo feature is off by default, and only the dev-dependency edge of `mitm-spool` on itself turns it on, so a normal build of the binary has neither the method nor the messages.

Spill_Files whose Record never arrives, or whose Batch fails before moving them, are deleted by the Batch_Key task when the Batch lands or fails. The capture spec deletes the ones it abandons with `discard` (Requirement 5 criterion 8 of the http-capture spec).

### Names in the Spool

```text
<spool>/lock                                         advisory lock file (Req 1.1, 2.15)
<spool>/tmp/                                         Tmp_Area, flat (Req 1.2)
  batch_<run>_<counter>.tmp                          in-progress Batch_File
  spill_<run>_<counter>.tmp                          Spill_File
  manifest_<run>_<counter>.tmp                       Landing_Manifest, one per Batch
  check_<run>.tmp                                    startup check file
<spool>/ready/<host-dir>/<kind>/<YYYYMMDD>/<HH>/<MM>/<batch-id>.yaml[.zst]
<spool>/ready/<host-dir>/payload/<record-id>_<tag>.bin
<spool>/journal/<YYYYMMDDTHHMMSS.NNNNNNNNNZ>_<pid>.log   Journal_Lines
```

`<run>` is the 32-hex run id and `<counter>` a 16-hex value from the run's `IdGenerator`, so every Staging_File name contains the run id (Requirement 7 criterion 3) and is unique. A Staging_File name matches `^(batch|spill|manifest)_[0-9a-f]{32}_[0-9a-f]{16}\.tmp$` or `^check_[0-9a-f]{32}\.tmp$`. The startup sweep deletes only names that match (Requirement 2 criterion 14).

Host directory names (Requirement 1 criteria 6 to 9):

`layout::host_dir_name(&NormalizedHost)` calls `layout::host_dir_name_bytes(&[u8])`, which holds the rules below on raw bytes. The byte-level function uses `mitm_ports::is_plain_dns_name`, so there is one Plain_DNS_Name test. Property 2 runs on arbitrary byte strings, including invalid UTF-8, through the byte-level function, and a host can hold exactly the bytes of any such string, so the property covers every host the type can hold.

- A Plain_DNS_Name is used byte for byte.
- Any other host becomes `_` followed by the host bytes, where each byte outside `[a-z0-9.-]` is written as `_` and two lowercase hex digits. `_` itself becomes `_5f`. A Plain_DNS_Name never starts with `_`, and inside the escaped form every `_` starts a 3-byte escape, so decoding is unambiguous and the mapping is injective. The result is never `.` or `..`, because it starts with `_`.
- The escape covers bracketed IPv6 literals without a special case: "[" is `_5b`, ":" is `_3a`, "]" is `_5d`, and "%" of a zone identifier is `_25`. So `[::1]` is `__5b_3a_3a1_5d` and `[2001:db8::1]` is `__5b2001_3adb8_3a_3a1_5d`. No other host maps to either name, by the injectivity above. An unbracketed `::1` is a different host and gets `__3a_3a1`, so the bracket marker survives in the directory name and the two never share a directory.
- The empty host is not a Plain_DNS_Name and gets the name `_`, which is 1 byte, is not `.` or `..`, and is the escape of no other host.
- A byte of 0x80 or above, a control character, "/", and a NUL are escaped like every other byte outside `[a-z0-9.-]`, so no host byte reaches the file system as itself except `[a-z0-9.-]`.
- If the result is longer than 255 bytes, no directory is created and every Batch of that host fails under Requirement 2 criterion 4 with the cause "host directory name too long". A 64-byte host gives at most 1 + 3 × 64 = 193 bytes, and a bracketed IPv6 literal without a zone identifier is at most 47 bytes, so its name is at most 142 bytes.

Identifiers (Requirement 1 criteria 12 to 17), with `T` the 26-character timestamp, `G` a generated id, and `S` a sequence number in 20 zero-padded decimal digits:

| Identifier | Form |
|---|---|
| HTTP_Record | `T_G`, T = Capture_Time, G = the exchange id |
| HTTP Batch, per-host Session Batch | `T_G`, T = Batch_Open_Time, G = a new id per Batch |
| WS_Record, SSE_Record | `T_G_S_tag`, G = Connection_Identifier, tag in `open`, `c2s`, `s2c`, `close` (WS) or `open`, `event`, `close` (SSE) |
| Session_Record | `T_G_S_tag`, G = Session_Identifier, tag in `open`, `settings`, `goaway`, `switch`, `close` |
| WS, SSE, per-session Session Batch | `T_G_S`, S = sequence number of the Batch's first Element |
| Payload_File | `<Record_Identifier>_<tag>.bin`, tag in `req`, `res`, `payload`, `decoded`, `trailing`, `undecoded`, `late` |

Every character is in `[0-9A-Za-z._-]`. `T` is the only part with capital letters (`T` and `Z` at fixed positions), so two identifiers that differ only in case are equal. Uniqueness across runs comes from the 128-bit run id. Generated ids within a run come from one counter.

For a per-connection key, Batch_File names sort by `T` (non-decreasing Batch_Open_Time per key, from the glossary rule) and then by `S`. The rename order of Requirement 4 criterion 7 makes Time_Buckets non-decreasing too, so a byte-wise walk lists Records in sequence order (Requirement 4 criterion 10).

### Batch_Key task: append

For each Record received:

1. **Move the payloads first** (Requirement 8 criteria 2, 5, 6). For each `Payload::Spilled` of the Record:
   1. Send the destination `ready/<host-dir>/payload/<record-id>_<tag>.bin` to the journal task as a manifest line, and await the reply.
   2. `sync_all` was done by `SpillFile::finish`. Create any missing `ready/<host-dir>` and `ready/<host-dir>/payload` with `create_dir` mode `0o700`, treating `AlreadyExists` as present.
   3. `rename_no_replace` the Spill_File to the destination.
   4. `sync_dir` the Payload_Directory, plus the parent of the highest directory created (Requirement 10 criterion 7).

   If any step fails, delete the Payload_Files this Record already moved, log the Record_Identifier, the failed operation, the path, and the cause, and drop the Record. No Element is written, and the Batch is not affected. The manifest lines for the dropped Record stay, and a later startup collection would only delete the same files again. Two failures that precede the moves behave the same way: when the Record's Host_Directory name cannot be formed (longer than 255 bytes), its Spill_Files are deleted and the Record is dropped with an `error` log, and the Landing_Manifest of a Batch is created by its first manifest line, which is the first payload move of the Batch when a Record has one, and otherwise the destination of the Batch_File at landing.
1. **Open the Batch** if the key has none: take the Batch_Open_Time (raised to the key's previous Batch_Open_Time when earlier), form the Batch_Identifier, and `create_new` `tmp/batch_<run>_<counter>.tmp` with mode `0o600`. When this step fails, the Payload_Files that step 1 moved for this Record are deleted, the failure is logged with the Batch_Identifier (`unopened` when none was formed), and the Record is dropped.
2. **Write the Element**: render the Record with `element::to_node` and `yaml::write_document`, pass the bytes through the encoder when compression is on, and `write_all` the output. Add the uncompressed length to the byte count and 1 to the Element count.
3. **Check triggers** in this order (Requirement 4 criterion 6): batching disabled (Requirement 4 criterion 8), Element count equals the Batch_Record_Limit, byte count at least the Batch_Byte_Limit, and the Record ends its Batch_Key. Finalize on the first that holds.

The age trigger runs in the same task: when `Clock::sleep` until `opened_at + Batch_Age_Limit` (monotonic) completes, the task finalizes. The task also checks the remaining age before it takes each queued Record, so a Record never joins a Batch whose limit has already elapsed. Shutdown finalizes every open Batch.

A failure in step 2 or 3 fails the Batch (see "Failing a Batch"). A later Record of the key opens a new Batch.

### Batch_Key task: finalize and land

1. Finish the zstd frame when compressing and write the rest. `sync_all` the Tmp_Area file and drop the handle (Requirements 6 criterion 2, 10 criterion 5).
2. Send the Batch_File's provisional destination to the journal task as a manifest line, after selecting the Time_Bucket in step 3. A Time_Bucket change in step 4 sends a new manifest line before the next call (Requirement 9 criterion 12).
3. Before each `create_dir` or `rename_no_replace` call for this Batch, read `Clock::now`, raise it to the run's latest Finalize_Time when it is earlier, and store it as the new latest (Requirement 3 criteria 2 and 3). The first reading is the Batch's Finalize_Time and selects its Time_Bucket (Requirement 3 criterion 1). No other Port call for this Batch happens between the reading and the call.
4. If a later reading is more than 1 second after the end of the selected Time_Bucket's minute, it becomes the new Finalize_Time and selects a new Time_Bucket. The change does not count as a rename attempt (Requirement 3 criterion 4).
5. Create each missing directory of `ready/<host-dir>/<kind>/<YYYYMMDD>/<HH>/<MM>` from the top down with `create_dir` mode `0o700`. `AlreadyExists` means present, and the mode of an existing directory is not changed (Requirement 1 criterion 18). Record which directories this attempt created.
6. `rename_no_replace` the Tmp_Area file to `<bucket>/<batch-id>.yaml[.zst]`.
   - `AlreadyExists`: fail the Batch (Requirement 2 criterion 3).
   - `NotFound` (a directory on the path was removed, for example by a Consumer): go back to step 3, up to 3 rename attempts in total, counting attempts made in an earlier Time_Bucket (Requirement 2 criterion 5).
   - Anything else, or a third failed attempt: fail the Batch.
7. `sync_dir` the Time_Bucket, every directory created in step 5 in this or an earlier attempt for this Batch, and the parent of the highest one (Requirement 10 criterion 6). A `sync_dir` that fails with `NotFound` for a directory that is not on the destination chain of the file that landed is skipped: a Consumer removed that directory of an earlier attempt, and it was empty because the file landed elsewhere, so there is nothing to flush and no Record is lost. `NotFound` or any other error on the destination chain, and any other error elsewhere, fails the Batch.
8. Send the Journal_Line (`ready/.../<file>` plus LF) to the journal task, then `DropManifest`. Requirement 9 criterion 11 is handled in the journal task (below). If that path reports failure, the task deletes every file in the Batch's manifest from the Ready_Area and logs the Batch as failed.
9. Delete the Spill_Files of this Batch's Records that are still in the Tmp_Area (Requirement 5 criterion 8 of the http-capture spec).

The task does not handle the next Record until step 9 is done, so the next Batch_File of the key cannot be renamed or take its first Finalize_Time reading earlier (Requirement 4 criterion 7).

### Failing a Batch

The one failure path, used by every failure of Requirement 2 criterion 4 and by Requirement 6 criterion 6:

1. Delete the Tmp_Area file if it exists.
2. Delete from the Ready_Area every Payload_File and Batch_File that the Batch's manifest lists (Requirement 8 criterion 7, Requirement 9 criterion 11). Ignore `NotFound`.
3. Delete the Batch's remaining Spill_Files and its Landing_Manifest.
4. Log at `error` level with `batch_id`, `elements`, and `cause` fields.
5. Clear the key's open Batch. No Record of the failed Batch is written again (Requirement 2 criterion 18).

A compression failure never falls back to an uncompressed write: the extension is fixed per run, and the failure path writes nothing.

### Time_Buckets and sealing

Requirement 3 criteria 5 and 6 follow from the landing steps, under the stated conditions (the clock does not go back, each call completes within 4 seconds of its reading):

- Every `create_dir` and rename call uses a reading `r` with `r < end(B) + 1 s`, where B is the selected bucket. Otherwise step 4 selects a newer bucket.
- The call completes before `r + 4 s < end(B) + 5 s`, so it finishes before B is a Sealed_Time_Bucket.
- An hour or day directory is only created for a bucket B inside it, so the same bound holds against the end of the hour or the day (Requirement 3 criterion 6).
- Within a run, Finalize_Times are non-decreasing (step 3). Across a restart, the condition that the clock never goes back means a new run's readings are later as well.

Property 11 checks this with `FakeClock` and a `MemFs::on_call` hook that adds up to 4 seconds of latency per call.

### Journal task

- **Creation** (Requirement 9 criteria 1 and 2): read `Clock::now` and render it. `read_dir` the Journal_Directory. If the latest 26-character timestamp prefix among the names found, or the timestamp of the last Journal_File this task created (so that a file that an external tool removed or renamed away still counts), is not earlier than the candidate, use that latest timestamp plus 1 ns. `create_new` `<ts>_<pid>.log` with mode `0o600`. At startup a failure is `StartupError::Journal`.
- **Append**: one `write_all` of the complete line (Requirement 9 criterion 4). No `sync_all`, ever (Requirement 9 criterion 10). The task keeps its `WritableFile` open for the life of the file and appends through that handle, never by path, so an external rename of the file does not redirect or stop the appends.
- **Close** (Requirement 9 criterion 19): every closing path calls one `close_current` step, which drops the handle so that nothing is appended to that file afterwards. A replacement is created only after this step has returned, so a Journal_File with a later timestamp proves that the older file's handle is closed. Nothing is written at close.
- **Rotation**, when enabled (Requirement 9 criterion 7): before appending a line, if the current file holds at least one line and either holds at least 64 MiB or was created at least one hour ago (monotonic), run `close_current`, then create the new file, then append the line there. The old file is left as it is.
- **SIGHUP** (Requirement 9 criterion 9): run `close_current`, then create the new file at once, whether or not rotation is enabled and whether or not the current file still has its name or exists. If the creation fails, the task has no current file, logs the path and the cause, and tries again before the next Journal_Line, which is handled as an append failure (below) if that also fails.
- **Shutdown** (Requirement 9 criterion 16): after the last Journal_Line of the exiting process has been appended, run `close_current` and create no replacement. Then the journal task ends. The `shutdown` of `SpoolHandle` returns after this step.
- **Order of a replacement**: the old handle is dropped first and the replacement is created second, always. A Consumer that sees a later-named Journal_File can therefore rely on the writer having closed the earlier file, and a kill between the two steps leaves the old file closed and no replacement, so the old file is still the newest and is not assumed final.
- **Append failure** (Requirement 9 criterion 11): create a new Journal_File and append the line there, after dropping the handle of the failed file, which may hold a partial line and is never appended to again; the replacement file's later timestamp makes it final. If the replacement or its append also fails, log the path and the cause and reply "failed" to the Batch_Key task, which deletes the Batch's files.
- **Landing_Manifest**: on a Batch's first manifest line, `create_new` `tmp/manifest_<run>_<counter>.tmp` (0600). Each line is one `write_all` of a path relative to the Spool path, plus LF. No sync: Requirement 9 criterion 15 accepts that a power loss loses recent manifest lines. `DropManifest` removes the file.
- The task appends only to files it created in this run (Requirement 9 criterion 3).

### Startup sequence

`SpoolWriter::start` runs these steps in order. A step that fails returns `StartupError`, and the binary logs it and exits with status 1 before any listener starts.

1. `create_dir(spool, 0o700)`, where `AlreadyExists` means present. `NotFound` means the parent is missing, and the error names it. No directory above the Spool path is created (Requirement 2 criterion 11). `metadata` confirms the result is a directory (Requirement 2 criterion 13).
2. `try_lock_exclusive(<spool>/lock, 0o600)`. `Ok(None)` gives `StartupError::AlreadyRunning`. Until this step succeeds, the writer creates, modifies, or deletes nothing in the Spool, apart from creating the lock file when it is missing (Requirement 2 criterion 15). The lock is held until the process exits.
3. For `tmp`, `ready`, and `journal`: `create_dir` with 0700 when missing, and `metadata` to confirm a directory (Requirement 2 criteria 11 and 13).
4. Compare `metadata(tmp).dev` and `metadata(ready).dev`. If they differ, return `CrossDevice` naming both (Requirement 2 criterion 12).
5. `create_new`, `write_all`, `sync_all`, and `remove_file` of `tmp/check_<run>.tmp` (Requirement 2 criterion 13). Then `sync_dir(spool)`, which flushes the entries `tmp`, `ready`, `journal`, and `lock`, and, only when step 1 created the Spool directory, `sync_dir` of its parent, which flushes the Spool's own entry. A failure is `StartupError::Io` naming the directory. The reason is that the Time_Bucket flush chain of Requirement 10 criterion 6 stops at the highest directory a Batch created, so it never flushes `ready` or the Spool. Without this step a power loss could revert the whole Ready_Area, including files that earlier landings reported as durable. Property 24 checks it on an empty `MemFs`.
6. **Collection** (Requirement 9 criterion 13): `read_dir(tmp)`. For each `manifest_*.tmp`, `read` it and, for each LF-terminated line that `layout::parse_ready_path` accepts as a Batch_File or Payload_File path under `ready/` (no `..`, no absolute path, every component in its grammar), `remove_file` it, ignoring `NotFound`. An unterminated final line is ignored, and so is a line that is not UTF-8. No Ready_Area directory is listed and no Journal_File is read. A manifest whose `read` fails (other than `NotFound`), or for which a `remove_file` of a named file fails (other than `NotFound`), is logged at `warn` with the path and cause, and collection goes on with the next line and the next manifest. Nothing is retried.
7. **Sweep** (Requirement 2 criterion 14, Requirement 7 criterion 4): `read_dir(tmp)` again and `remove_file` every Staging_File name, a Landing_Manifest whose collection failed in step 6 included. A failure is logged with the path and cause, and startup continues (Requirement 7 criterion 5). Other names are left alone. The writer never retries: a Ready_Area file that step 6 could not delete stays, and the Consumer sees the Batch as a gap, as it does for any lost Batch.
8. Create the first Journal_File.
9. Spawn the dispatcher and journal tasks and return the handle.

Nothing else reads or repairs the Spool (Requirement 10 criterion 9).

### YAML emitter

```rust
pub enum Node {
    Str(String),
    Int(u64),          // checked: at most 9_007_199_254_740_991
    Bool(bool),
    Seq(Vec<Node>),
    Map(Vec<(&'static str, Node)>),
}

/// Appends one document: "---\n", then the root mapping in block style, two spaces
/// per level. An empty sequence is written as `[]`.
pub fn write_document(root: &Node, out: &mut Vec<u8>);
```

- Keys are `&'static str` from `element.rs`, written plain. Every key in the schema is a lowercase identifier of 1 to 64 characters that is not a reserved word, and a unit test checks the whole key list against Requirement 5 criterion 5.
- Strings are always double-quoted. `scalar::escape` writes `\"`, `\\`, `\0`, `\a`, `\b`, `\t`, `\n`, `\v`, `\f`, `\r`, `\e`, `\N` (U+0085), `\L` (U+2028), and `\P` (U+2029) for those characters, `\xHH` for the other characters in U+0000 to U+001F and U+007F to U+009F, `\uHHHH` for U+FEFF, U+FFFE, and U+FFFF, and every other character literally (Requirement 5 criterion 4). While writing this design, the table was checked against PyYAML for every code point from U+0000 to U+2FFF plus samples up to U+10FFFF, and all 12,298 round-tripped.
- A long string stays on one line. YAML imposes no line length, and folding would add rules.
- No directive, tag, anchor, alias, flow mapping, or `...` marker is ever written (Requirement 5 criterion 1).

### Compression

```rust
pub struct FrameWriter { encoder: zstd::stream::raw::Encoder<'static>, buf: Vec<u8> }
impl FrameWriter {
    pub fn new() -> io::Result<Self>; // level 3, WindowLog 23, checksum on, no dictionary
    /// Compress `element` and flush, returning bytes to append to the file.
    pub fn element(&mut self, element: &[u8]) -> io::Result<&[u8]>;
    /// End the frame, returning the final bytes.
    pub fn finish(&mut self) -> io::Result<&[u8]>;
}
```

The frame header records a window of at most 8 MiB (Requirement 6 criterion 1). The content size is unknown when the frame starts, so the content-size field is omitted. The exact `raw::Encoder` method names (`set_parameter`, `run`, `flush`, `finish` of the `Operation` trait) are checked against the zstd 0.14 documentation when the task is implemented; Context7 had no usable entry for the crate while this design was written.

## Data Models

### Settings

The binary adds a `[spool]` section to `ConfigFile` and the matching flags, under Requirement 5 criterion 2 of the foundation spec. Each setting resolves as flag, then Config_File, then default.

| Setting | Config_File key | Flag | Default | Valid values |
|---|---|---|---|---|
| Spool path | `spool.path` | `--spool-path` | none: no spool, no Records (Requirement 2.17) | An absolute, non-empty path |
| Batching | `spool.batching` | `--batching` | `true` | `true`, `false` |
| Batch_Record_Limit | `spool.batch_record_limit` | `--batch-record-limit` | `1000` | Whole number 1 to 1,000,000 |
| Batch_Age_Limit | `spool.batch_age_limit` | `--batch-age-limit` | `60` (seconds) | Whole number 1 to 3,600 |
| Batch_Byte_Limit | `spool.batch_byte_limit` | `--batch-byte-limit` | `67108864` (64 MiB) | Whole number of at least 1 |
| Inline_Payload_Limit | `spool.inline_payload_limit` | `--inline-payload-limit` | `1048576` (1 MiB) | Whole number of at least 0 |
| Compression | `spool.compression` | `--compression` | `false` | `true`, `false` |
| Session batching | `spool.session_batching` | `--session-batching` | `per-host` | `per-host`, `per-session` |
| Journal rotation | `spool.journal_rotation` | `--journal-rotation` | `true` | `true`, `false` |

The two booleans that default to `true` take an explicit value (`--batching false`), so a flag can turn them off. Every value is validated even when batching is disabled (Requirement 4 criterion 12). An invalid value is reported as `invalid setting <setting> = "<value>": <reason>` and exits with status 2, like every other setting.

### Journal_File format

A Journal_File is a sequence of LF-terminated Journal_Lines, and nothing else.

```text
journal-file     = *journal-line
journal-line     = "ready/" path-without-LF LF            ; one Batch_File, relative to the Spool path
```

- Every Journal_Line begins with `ready/`, because every Batch_File is in the Ready_Area.
- The newest Journal_File is never assumed final, whether its run is still going or was killed. A kill can leave bytes at its end that no LF follows. They are not a Journal_Line, which Requirement 9 criterion 14 tells a Consumer to ignore, and only the newest file can have them.

Example, a file of two Journal_Lines:

```text
ready/api.example.com/http/20260101/12/00/20260101T120012.482913706Z_0123456789abcdef0123456789abcdef-0000000000000003.yaml
ready/api.example.com/http/20260101/12/01/20260101T120107.101010101Z_0123456789abcdef0123456789abcdef-0000000000000004.yaml
```

### Consumer contract for Journal_Files

This is the contract Requirement 9 criterion 19 gives a Consumer, and `spool-format.md` repeats it with examples.

1. Read a Journal_File line by line. Ignore trailing bytes that no LF follows. Treat every line as a Journal_Line.
2. A Journal_File is **final** exactly when the Journal_Directory holds a Journal_File with a later 26-character timestamp (compare the timestamp prefix of the names, not the whole names, so a name an external tool changed still compares correctly). The Spool_Writer appends only to the newest Journal_File it created and creates a newer one only after closing the older one, so it appends nothing to a final file, and a Consumer or an external tool may read it to its end once, compress it, move it, or delete it.
3. The newest Journal_File is **not final**, and a Consumer never assumes it is. It is either being appended to by a running process, idle, or left by a process that died, and a Consumer cannot tell which and does not need to: it reads the lines it has not read, and waits for a newer file before it treats the file as done.
4. A rename never makes a file final. An external tool that renames the current file and then signals SIGHUP (logrotate's `postrotate`) races with the writer, which keeps appending through its open handle to the renamed file until the journal task handles SIGHUP. The existence of a newer Journal_File is the acknowledgement that SIGHUP or rotation was handled and the old handle closed. A tool should compress, move, or delete only a file that is final, by waiting after the SIGHUP until a newer Journal_File exists, or by running its compression step on the next cycle (logrotate's `delaycompress`). `copytruncate` is not supported, because the writer would keep its offset and append past the truncation.
5. A Consumer remembers its read position per file name. When the name it follows has changed because a tool renamed the file, it finds the file again by the timestamp prefix and the pid in the name.

### Element schema, version 1

This is the normative schema of Requirement 5 criteria 2, 9, 11 to 15. Each Element is one YAML document whose root mapping holds the keys below, in the order listed. "Req" is `yes` when the key is always present for that kind, and `opt` when it is omitted when the value is absent (Requirement 5 criterion 13). The `Req` column of a key in a list item applies within that item.

Value types:

| Type | Encoding |
|---|---|
| `str` | Double-quoted string. |
| `int` | Plain decimal integer from 0 to 9,007,199,254,740,991. |
| `bool` | `true` or `false`. |
| `ts` | `str` in the 26-character timestamp form (Requirement 1 criterion 12). |
| `id` | `str` of a generated id, `<32 hex>-<16 hex>`. |
| `text` | A captured byte string that is not a payload. A `str` when the bytes are valid UTF-8, otherwise a mapping `{encoding: "base64", data: <str>}` (RFC 4648 section 4, with padding) (Requirement 5 criterion 12). |
| `payload` | A mapping, one of `{encoding: "utf8", length: <int>, data: <str>}`, `{encoding: "base64", length: <int>, data: <str>}`, or `{encoding: "file", length: <int>, path: <str>}`. `length` is the number of captured bytes. `path` is the Payload_File path relative to the Spool path, with `/` separators (Requirement 8 criterion 4). Inline data never exceeds the Inline_Payload_Limit (Requirement 5 criterion 6). |
| `fields` | A sequence, in received order, of mappings `{name: <text>, value: <text>}`, one per field, with repeats kept (Requirement 5 criterion 11). |
| `codings` | A sequence of `str` from `gzip`, `deflate`, `br`, and `zstd`, in the order they were listed. |
| `interim` | A sequence, in received order, of mappings `{status: <int>, headers: <fields>}`. |
| `enum(a, b)` | A `str` with one of the listed values. |

Envelope, the first keys of every Element (Requirement 5 criteria 2 and 9):

| Key | Type | Req | Meaning |
|---|---|---|---|
| `kind` | `enum` | yes | One of `http_exchange`, `ws_open`, `ws_message`, `ws_close`, `sse_open`, `sse_event`, `sse_close`, `session_open`, `session_settings`, `session_goaway`, `session_switch`, `session_close`. |
| `schema_version` | `int` | yes | `1` for this schema. |
| `record_id` | `str` | yes | The Record_Identifier. |
| `capture_time` | `ts` | yes | The Capture_Time. |
| `session_id` | `id` | yes | The Session_Identifier. |
| `host` | `text` | yes | The Normalized_Host bytes (`NormalizedHost::as_bytes`), written through `Text::from_bytes`: a `str` when the bytes are valid UTF-8 (including the empty host, as `""`, and an IPv6 literal with its brackets, as `"[::1]"`), otherwise `{encoding: "base64", data: <str>}` (Requirement 5 criterion 12). The decoder maps either form back to the same bytes and builds the host with `NormalizedHost::from_normalized`. |
| `connection_id` | `id` | yes for `ws_*` and `sse_*` | The Connection_Identifier. |
| `sequence` | `int` | yes for `ws_*`, `sse_*`, `session_*` | The sequence number within the connection or Session. |
| `exchange` | `int` | yes for `http_exchange`, `ws_open`, `sse_open` | The Exchange_Number. |

`http_exchange` (Requirement 3 of the http-capture spec, Requirement 4 of the http2 spec):

| Key | Type | Req | Meaning |
|---|---|---|---|
| `protocol` | `enum(HTTP/1.0, HTTP/1.1, HTTP/2)` | yes | Request protocol version. |
| `method` | `text` | yes | Request method. |
| `url` | `text` | yes | Absolute request URL. |
| `request_headers` | `fields` | yes | Request header fields, pseudo-header fields included on HTTP/2. |
| `request_body` | `payload` | yes | Request body bytes, empty when there is none. |
| `request_body_incomplete` | `bool` | opt | `true` when the request body ended early. Omitted otherwise. |
| `request_body_decoded` | `bool` | yes | Whether a coding was removed from the stored request body. |
| `request_body_codings` | `codings` | opt | Codings removed. Present exactly when `request_body_decoded` is `true`. |
| `request_trailers` | `fields` | opt | Request Trailers. |
| `interim_responses` | `interim` | opt | Interim_Responses. |
| `status` | `int` | opt | Response status code. Omitted when no response head arrived, and then every key down to `response_trailers` is omitted too. |
| `reason` | `text` | opt | Reason phrase (HTTP/1.x only). |
| `response_headers` | `fields` | opt | Present with `status`. |
| `response_body` | `payload` | opt | Present with `status`. |
| `response_body_incomplete` | `bool` | opt | `true` when the response body ended early. |
| `response_body_decoded` | `bool` | opt | Present with `status`. |
| `response_body_codings` | `codings` | opt | Present exactly when `response_body_decoded` is `true`. |
| `response_trailers` | `fields` | opt | Response Trailers. |
| `elapsed_ms` | `int` | yes | Milliseconds from the Capture_Time to the last response byte or to the failure. |
| `error` | `str` | opt | Non-empty error description of a failed exchange. |
| `stream_id` | `int` | opt | HTTP/2 stream identifier. For a Pushed_Exchange, the promised stream. |
| `pushed` | `bool` | opt | `true` for a Pushed_Exchange. Omitted otherwise. |
| `pushed_by_stream_id` | `int` | opt | The stream that carried the PUSH_PROMISE. Present exactly when `pushed` is present. |

`ws_open`: `url` (`text`, yes), `request_headers` (`fields`, yes), `status` (`int`, yes), `response_headers` (`fields`, yes). These are the handshake's request and response.

`ws_message`:

| Key | Type | Req | Meaning |
|---|---|---|---|
| `direction` | `enum(c2s, s2c)` | yes | Sender. |
| `opcode` | `enum(text, binary)` | yes | Message opcode. |
| `payload` | `payload` | yes | Message bytes after reassembly, unmasking, and inflation. |
| `inflated` | `bool` | yes | Whether permessage-deflate inflation produced the bytes. |
| `inflate_failed` | `bool` | yes | Whether inflation failed. |
| `error` | `str` | opt | Present exactly when `inflate_failed` is `true`. |
| `decoded` | `payload` | opt | Inflated bytes of a whole-message gzip or zlib stream (Requirement 5 of the ws-sse spec). |
| `decoded_format` | `enum(gzip, zlib)` | opt | Present exactly when `decoded` is present. |

`ws_close`:

| Key | Type | Req | Meaning |
|---|---|---|---|
| `message_count` | `int` | yes | Data_Messages observed in both directions. |
| `close_frames` | sequence | opt | One item per close frame observed: `peer` (`enum(client, server)`, yes), `code` (`int`, opt), `reason` (`text`, opt). |
| `end_reason` | `enum(close_frame, client_closed, upstream_closed, stream_reset, half_closed_timeout, error, capture_stopped, shutdown)` | yes | Why the connection ended. |
| `error` | `str` | opt | Present exactly when `end_reason` is `error`. |

`sse_open`: `protocol`, `method`, `url`, `request_headers`, `request_body` (the bytes received before the response headers), `request_body_incomplete`, `interim_responses`, `status` (yes), `reason`, `response_headers` (yes), `body_codings` (`codings`, yes, empty when none were removed), `stream_id`, `pushed`, `pushed_by_stream_id`. Each key has the type and meaning of the `http_exchange` key with the same name.

`sse_event`: `payload` (`payload`, yes), the SSE_Event bytes including the terminating blank line.

`sse_close`:

| Key | Type | Req | Meaning |
|---|---|---|---|
| `event_count` | `int` | yes | Event SSE_Records produced for the stream. |
| `trailing` | `payload` | yes | SSE_Body bytes after the last complete SSE_Event. |
| `response_trailers` | `fields` | opt | Response Trailers. |
| `late_request_body` | `payload` | yes | Request body bytes received after the response headers. |
| `late_request_body_incomplete` | `bool` | opt | `true` when the request body ended early. |
| `end_reason` | `enum(normal_end, client_disconnect, upstream_error, decode_error, capture_error)` | yes | Why the stream ended. |
| `error` | `str` | opt | Present exactly when `end_reason` is not `normal_end` or `client_disconnect`. |
| `undecoded` | `payload` | opt | For `decode_error`, the bytes from the first byte that could not be decoded to the last byte received. |

`session_open`:

| Key | Type | Req | Meaning |
|---|---|---|---|
| `scheme` | `enum(http, https)` | yes | Scheme. |
| `authority` | `text` | yes | Target authority as received. |
| `server_name` | `text` | opt | Server name from the ClientHello. |
| `client_alpn` | sequence of `text` | opt | Client ALPN_Protocol list in received order. |
| `server_alpn` | `text` | opt | ALPN_Protocol the upstream server selected. |
| `listener_kind` | `enum(proxy, transparent)` | yes | Kind of the accepting listener. |
| `listener_address` | `str` | yes | Its address, as `ip:port`. |
| `protocol` | `enum(HTTP/1.x, HTTP/2)` | yes | Protocol parsed. |

`session_settings`: `direction` (`enum(c2s, s2c)`, yes) and `settings` (yes), a sequence in received order of `{id: <int>, value: <int>}`, unrecognized identifiers included.

`session_goaway`: `direction` (yes), `last_stream_id` (`int`, yes), `error_code` (`int`, yes), `debug_data` (`text`, yes, empty when none).

`session_switch`: `from_protocol` (`enum(HTTP/1.x, HTTP/2)`, yes), `to_protocol` (`enum(HTTP/2, WebSocket)`, yes), `connection_id` (`id`, opt, present for a WebSocket upgrade).

`session_close`: `exchange_count` (`int`, yes), `end_reason` (`enum(client_closed, upstream_closed, target_changed, error, capture_stopped, shutdown)`, yes), `error` (`str`, opt, present exactly when `end_reason` is `error`).

Schema version rule (Requirement 5 criterion 14): removing a key, or changing a key's type, meaning, or allowed values in a way an existing Consumer would misread, raises `schema_version`. Adding an optional key does not. A capture spec that needs a key adds it to this schema and to the spool format Steering_Document in the same change.

### Reference Elements

One complete Element per kind, as one YAML stream. The same text is kept in `.kiro/steering/project/spool-format.md` and in `crates/mitm-spool/tests/fixtures/reference-elements.yaml`, and `reference_elements.rs` requires this copy in design.md to equal the fixture too, so a change to the stream edits all three together. The test `reference_elements.rs` builds the matching Records and requires `element::to_node` to produce these bytes exactly. While writing this design, the stream was checked with a script against the rules above: every value is double-quoted unless it is an integer or a boolean, every key fits Requirement 5 criterion 5, key order and required keys match the tables, identifiers split into their components, and payload lengths match the decoded data.

```yaml
---
kind: "http_exchange"
schema_version: 1
record_id: "20260321T141507.123456789Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000003"
capture_time: "20260321T141507.123456789Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
exchange: 2
protocol: "HTTP/1.1"
method: "POST"
url: "https://api.example.com/v1/items?limit=2"
request_headers:
  - name: "Host"
    value: "api.example.com"
  - name: "Content-Type"
    value: "application/json"
  - name: "X-Thumbnail"
    value:
      encoding: "base64"
      data: "/9j/4A=="
  - name: "yes"
    value: "null"
  - name: "0o17"
    value: "~"
  - name: ""
    value: "12"
request_body:
  encoding: "utf8"
  length: 17
  data: "{\"name\":\"widget\"}"
request_body_decoded: false
request_trailers:
  - name: "X-Request-Digest"
    value: "sha-256=abc"
interim_responses:
  - status: 100
    headers: []
status: 201
reason: "Created"
response_headers:
  - name: "Content-Type"
    value: "application/json"
  - name: "Content-Encoding"
    value: "gzip"
response_body:
  encoding: "file"
  length: 5242880
  path: "ready/api.example.com/payload/20260321T141507.123456789Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000003_res.bin"
response_body_decoded: true
response_body_codings:
  - "gzip"
elapsed_ms: 48
---
kind: "ws_open"
schema_version: 1
record_id: "20260321T141510.000100000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005_00000000000000000000_open"
capture_time: "20260321T141510.000100000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005"
sequence: 0
exchange: 4
url: "https://api.example.com/socket"
request_headers:
  - name: "Upgrade"
    value: "websocket"
  - name: "Sec-WebSocket-Key"
    value: "dGhlIHNhbXBsZSBub25jZQ=="
status: 101
response_headers:
  - name: "Upgrade"
    value: "websocket"
  - name: "Sec-WebSocket-Accept"
    value: "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
---
kind: "ws_message"
schema_version: 1
record_id: "20260321T141511.250000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005_00000000000000000001_c2s"
capture_time: "20260321T141511.250000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005"
sequence: 1
direction: "c2s"
opcode: "binary"
payload:
  encoding: "base64"
  length: 25
  data: "H4sIAAAAAAAC/8tIzcnJBwCGphA2BQAAAA=="
inflated: false
inflate_failed: false
decoded:
  encoding: "utf8"
  length: 5
  data: "hello"
decoded_format: "gzip"
---
kind: "ws_close"
schema_version: 1
record_id: "20260321T141530.500000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005_00000000000000000002_close"
capture_time: "20260321T141530.500000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005"
sequence: 2
message_count: 1
close_frames:
  - peer: "client"
    code: 1000
    reason: "bye"
  - peer: "server"
    code: 1000
end_reason: "close_frame"
---
kind: "sse_open"
schema_version: 1
record_id: "20260321T141512.000000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000007_00000000000000000000_open"
capture_time: "20260321T141512.000000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000007"
sequence: 0
exchange: 5
protocol: "HTTP/1.1"
method: "GET"
url: "https://api.example.com/events"
request_headers:
  - name: "Accept"
    value: "text/event-stream"
request_body:
  encoding: "utf8"
  length: 0
  data: ""
status: 200
reason: "OK"
response_headers:
  - name: "Content-Type"
    value: "text/event-stream"
  - name: "Content-Encoding"
    value: "gzip"
body_codings:
  - "gzip"
---
kind: "sse_event"
schema_version: 1
record_id: "20260321T141513.750000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000007_00000000000000000001_event"
capture_time: "20260321T141513.750000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000007"
sequence: 1
payload:
  encoding: "utf8"
  length: 13
  data: "data: hello\n\n"
---
kind: "sse_close"
schema_version: 1
record_id: "20260321T141520.000000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000007_00000000000000000002_close"
capture_time: "20260321T141520.000000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000007"
sequence: 2
event_count: 1
trailing:
  encoding: "utf8"
  length: 0
  data: ""
late_request_body:
  encoding: "utf8"
  length: 0
  data: ""
end_reason: "normal_end"
---
kind: "session_open"
schema_version: 1
record_id: "20260321T141500.000000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001_00000000000000000000_open"
capture_time: "20260321T141500.000000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
sequence: 0
scheme: "https"
authority: "api.example.com:443"
server_name: "api.example.com"
client_alpn:
  - "h2"
  - "http/1.1"
server_alpn: "http/1.1"
listener_kind: "transparent"
listener_address: "127.0.0.1:443"
protocol: "HTTP/1.x"
---
kind: "session_settings"
schema_version: 1
record_id: "20260321T150000.100000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-000000000000000b_00000000000000000001_settings"
capture_time: "20260321T150000.100000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-000000000000000b"
host: "api.example.com"
sequence: 1
direction: "s2c"
settings:
  - id: 1
    value: 4096
  - id: 255
    value: 7
---
kind: "session_goaway"
schema_version: 1
record_id: "20260321T150030.000000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-000000000000000b_00000000000000000002_goaway"
capture_time: "20260321T150030.000000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-000000000000000b"
host: "api.example.com"
sequence: 2
direction: "s2c"
last_stream_id: 7
error_code: 0
debug_data: "graceful shutdown"
---
kind: "session_switch"
schema_version: 1
record_id: "20260321T141510.020000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001_00000000000000000001_switch"
capture_time: "20260321T141510.020000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
sequence: 1
from_protocol: "HTTP/1.x"
to_protocol: "WebSocket"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005"
---
kind: "session_close"
schema_version: 1
record_id: "20260321T141535.000000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001_00000000000000000002_close"
capture_time: "20260321T141535.000000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
sequence: 2
exchange_count: 6
end_reason: "upstream_closed"
```

## Correctness Properties

*A property is a characteristic or behavior that should hold true across all valid executions of a system — essentially, a formal statement about what the system should do. Properties serve as the bridge between human-readable specifications and machine-verifiable correctness guarantees.*

### Prework summary

The `prework` tool holds the analysis of every criterion. Criteria that the analysis marks as examples or structural checks are listed in "Requirements coverage" with the test that covers them. After reflection, these groups each became one property:

- The path, naming, and charset rules of Requirement 1 are pure functions, so one property per function covers them (Properties 1 to 4).
- Every "failed write under Requirement 2 criterion 4" in other criteria goes through the single failure path, so Property 8 injects a failure at every Port call. Properties 9 and 26 add only the extra deletions of Requirements 8 criterion 7 and 9 criterion 11.
- Requirement 3 criteria 1 to 4 are branches of one selection rule (Property 10). Criteria 5 and 6 are its consequence under latency (Property 11).
- The finalize triggers of Requirement 4 interact, so one property generates them together (Property 13).
- Requirement 10 criteria 1 to 4 are checked at every kill point in one sweep (Property 23), and criterion 8 at every power-loss point (Property 24).
- The finality rule of Requirement 9 criterion 19 is Property 29. Property 28 is withdrawn with Requirement 9 criterion 18, and its number is not reused. Property 29 checks the Consumer rule against a rename by an external tool, the race that the rule exists for.

### Property 1: Ready_Area paths have the defined shape

*For any* Normalized_Host, Record kind, and Finalize_Time, the Time_Bucket path is `ready/<host-dir>/<kind>/<YYYYMMDD>/<HH>/<MM>` with the UTC fields of that time zero-padded, `<kind>` is `http`, `ws`, `sse`, or `session` according to the Record kind, the Payload_Directory is `ready/<host-dir>/payload`, and the Host_Directory does not depend on the port in a Record's URL.

**Validates: Requirements 1.3, 1.4, 1.5, 3.1, 8.9**

### Property 2: Host directory names are safe and injective

*For any* two different byte strings, generated as arbitrary bytes and not only as valid UTF-8 (and so for any two different Normalized_Hosts, including the empty host, bracketed IPv6 literals and their unbracketed forms, hosts with "_", "%", control characters, non-ASCII bytes or invalid UTF-8, and hosts of any length), their Host_Directory names differ. Each name uses only `[a-z0-9._-]`, is not `.` or `..`, has no `/`, equals the host for a Plain_DNS_Name, starts with `_` otherwise, and is at most 255 bytes for a host of at most 64 bytes. *For any* host whose name would exceed 255 bytes, no directory is created and its Batches fail.

**Validates: Requirements 1.6, 1.7, 1.8, 1.9**

### Property 3: Identifiers render to their defined components

*For any* Record and Batch, the timestamp rendering equals an independent civil-date computation in the 26-character form. Splitting the Record_Identifier or Batch_Identifier at `_` yields exactly the components of its row in "Names in the Spool", and the Batch_File name is the Batch_Identifier plus the run's single extension. Every name uses only `[0-9A-Za-z._-]` and is at most 255 bytes.

**Validates: Requirements 1.10, 1.12, 1.13, 1.14, 1.15, 1.17, 5.10, 8.3**

### Property 4: Identifiers never repeat across runs

*For any* sequence of simulated runs on one Spool, each with its own random `RunId`, and any workload in each, no two Record_Identifiers, Batch_Identifiers, generated ids, or Staging_File names are equal when compared without regard to ASCII case. This includes runs whose Batch_Files a simulated Consumer deleted. Every generated id has the form `<32 lowercase hex>-<16 lowercase hex>`.

**Validates: Requirements 1.11, 1.16, 2.10, 7.3**

### Property 5: Directory and file modes

*For any* landing sequence over directories that are partly pre-created with arbitrary modes, and with another writer creating a directory between two calls, every directory the writer creates has mode 0700 and every pre-existing directory keeps its mode. A concurrently created directory is treated as existing. Every Batch_File, Spill_File, and Payload_File has mode 0600 in the Tmp_Area and in the Ready_Area.

**Validates: Requirements 1.18, 1.19, 8.2**

### Property 6: Nothing reaches the Ready_Area before it is complete and flushed

*For any* workload, every file in the Ready_Area got there through one `rename_no_replace` from a Tmp_Area Staging_File, never through `create_new`, `write_all`, or a copy. For a Batch_File, the call log shows, before that rename: every Element written, the zstd frame finished when compressing, its `sync_all`, the rename and directory flush of every Payload_File it references, and its manifest line. Every Staging_File is created directly in the Tmp_Area.

**Validates: Requirements 1.2, 2.1, 2.2, 7.1, 7.2, 8.5, 9.12, 10.5, 10.7**

### Property 7: Landed files are never touched again

*For any* workload that ends successfully, after a Batch_File's rename, no Port call names that file or a Payload_File its Elements reference, apart from the deletions of Requirements 8 criteria 6 and 7 and 9 criteria 11 and 13. No call removes or renames a Ready_Area directory.

**Validates: Requirements 2.6, 2.7, 8.9**

### Property 8: A failure at any Port call drops only its own Batch

*For any* workload and *for any* single call (by operation and call number) at which an injected failure fires during append, serialization, compression, write, `sync_all`, `create_dir`, or rename, the Ready_Area contains no file of the affected Batch, the Tmp_Area contains no Staging_File of that Batch, one log entry names its Batch_Identifier, Element count, and cause, none of its Records appears in any other Batch_File, and every other Batch of every key, including later Batches of the same key, lands with its Records. A Record whose payload move fails is the only Record dropped, its already-moved Payload_Files are deleted, and its Batch continues.

**Validates: Requirements 2.3, 2.4, 2.18, 6.6, 8.6**

### Property 9: A failed Batch takes its Payload_Files with it

*For any* Batch that fails after one or more of its Records' Payload_Files were moved, every such Payload_File is absent from the Ready_Area afterward.

**Validates: Requirements 8.7**

### Property 10: Finalize_Time selection and rename retries

*For any* sequence of clock readings, including backward jumps, and *for any* pattern of directory removals between calls, each Batch_File lands in the Time_Bucket of its Finalize_Time, independent of its Batch_Open_Time and Capture_Times. Finalize_Times are non-decreasing within a run, and the first equals its reading. A reading more than 1 second after the selected bucket's minute moves the next call to the new bucket without counting as an attempt. At most 3 rename attempts are made per Batch_File, and directories missing before a rename are recreated. Every `create_dir` and rename of a Batch_File is directly preceded by a clock reading, with no other Port call for that Batch in between.

**Validates: Requirements 2.5, 3.1, 3.2, 3.3, 3.4**

### Property 11: Sealed Time_Buckets receive nothing

*For any* workload whose clock never goes back and whose every Port call takes at most 4 seconds of simulated latency, no `create_dir` or rename call for a minute, hour, or day directory completes later than 5 seconds after the end of that minute, hour, or day. This holds even when a test removes the directory just before the call.

**Validates: Requirements 3.5, 3.6**

### Property 12: Batches follow their Batch_Key

*For any* interleaving of Records from many Batch_Keys, each Batch_File holds Records of one Batch_Key only, in the order they were appended, and each key has at most one open Batch at a time. Under per-host Session batching all Session_Records of a host share Batches named `T_G`. Under per-session batching each Session has its own Batches named `T_G_S`.

**Validates: Requirements 1.4, 4.1, 1.13, 1.15**

### Property 13: The first trigger finalizes, and only then

*For any* Record limit, byte limit, age limit, batching setting, and sequence of Records and clock advances, each Batch is finalized exactly at the first of: the Element count reaching the Batch_Record_Limit, the byte count reaching the Batch_Byte_Limit, the Batch_Age_Limit passing in monotonic time, a close Record of its connection or per-session Session, or (with batching disabled) its first Element. No Element is appended after that. An Element larger than the Batch_Byte_Limit is written whole.

**Validates: Requirements 4.2, 4.3, 4.4, 4.6, 4.8, 4.13**

### Property 14: Ages ignore the wall clock

*For any* sequence of `FakeClock::set_wall` jumps, forward or backward, during an open Batch, the Batch finalizes when the monotonic time since its first Element reaches the Batch_Age_Limit, and journal rotation by age fires after one hour of monotonic time.

**Validates: Requirements 4.3, 9.7**

### Property 15: Per-connection Batch_Files list Records in order

*For any* WebSocket connection, SSE_Stream, or per-session Session whose Records span several Batch_Files and Time_Buckets, with clock jumps backward, walking the Time_Buckets in byte-wise path order, the file names in byte-wise order, and the Elements in list order gives strictly increasing sequence numbers. Each key's renames happen one after another, in the order the Batches were opened.

**Validates: Requirements 4.7, 4.10**

### Property 16: Placement within the age bound

*For any* workload where every Port call for a Batch_File together takes at most 500 ms of simulated latency and each Batch is at most 1 MiB uncompressed, every Element is in the Ready_Area no later than 1 second after the later of: the Batch_Age_Limit passing since its Record was appended, and its key's previous Batch finishing its rename.

**Validates: Requirements 4.9**

### Property 17: Graceful_Shutdown leaves nothing behind

*For any* set of open Batches and pending Records when `shutdown` is called, every Record is appended, every Batch has landed or failed, every landed Batch_File has a Journal_Line, and the Tmp_Area holds no Staging_File of the run.

**Validates: Requirements 4.5, 7.7, 9.16**

### Property 18: Invalid settings are rejected

*For any* value outside the valid range of each spool setting, including invalid values while batching is disabled, validation fails and the error names the setting and the value. *For any* valid values, validation succeeds and preserves them.

**Validates: Requirements 4.12, 4.15**

### Property 19: The emitter writes only the allowed YAML

*For any* Records, the Batch_File bytes are UTF-8 with no byte order mark, and every document starts with `---` and has a mapping root. They contain no directive, tag, anchor, alias, flow mapping, document end marker, or null. Every string is double-quoted with exactly the escapes of Requirement 5 criterion 4. Every key fits Requirement 5 criterion 5 and is unique in its mapping, and every other scalar is an in-range plain integer or `true` or `false`. *For any* string, `escape` followed by a YAML double-quoted scalar parse returns the string.

**Validates: Requirements 5.1, 5.3, 5.4, 5.5, 5.13**

### Property 20: Records round-trip through their Elements

*For any* Record, writing it as an Element and reading the Batch_File with each of the two independent YAML 1.2 readers (`saphyr` and the strict subset reader) and the Record decoder (which reads `host`, as a string or as labelled base64, into the same bytes with `NormalizedHost::from_normalized`) gives back an equal Record from each. Inline payloads decode per their label, and file payloads are read from their Payload_File with the stated length. Header lists keep order, case, and repeats. A header field is a mapping item `{name: "...", value: ...}` in a sequence, with the name and the value as double-quoted string values and never as mapping keys, so a header named `yes`, `no`, `y`, `n`, `on`, `off`, `true`, `false`, `null`, `~`, `0o17`, `12`, `.inf`, an empty name, a name with non-ASCII or binary bytes, or a value of any of those words comes back verbatim from both readers. The generator `yaml_special_headers` in `tests/support/records.rs` produces such names and values explicitly, alone and mixed with ordinary fields, in header fields, Trailers, and `interim` header lists. Byte strings that are not UTF-8 come back exactly, a `host` of arbitrary bytes (empty, invalid UTF-8, bracketed IPv6) comes back as the same bytes, and every envelope key has the same name and meaning in every kind. Every payload larger than the Inline_Payload_Limit is a `file` payload whose Payload_File holds exactly its bytes, whether or not compression is on.

**Validates: Requirements 5.2, 5.6, 5.7, 5.9, 5.11, 5.12, 8.1, 8.4**

### Property 21: Withdrawn

The YAML 1.1 and YAML 1.2 equivalence check is removed, because YAML 1.1 compatibility is not a goal (Requirement 5 criterion 8 is withdrawn). The other properties keep their numbers.

### Property 22: Compressed Batch_Files are one bounded zstd frame

*For any* Batch with compression enabled, the file is named `.yaml.zst` and holds exactly one Zstandard frame: the bytes start with the frame magic number, the window descriptor gives at most 8 MiB, no dictionary id is set, and the frame ends at the last byte. Decompressing it gives exactly the bytes of the same Batch written with compression disabled, which is named `.yaml`.

**Validates: Requirements 6.1, 6.2, 6.3, 6.5**

### Property 23: An abrupt kill at any call leaves a valid Ready_Area

*For any* workload and *for any* call index `n`, freezing the `MemFs` after `n` calls, taking a `Process` crash image, and starting a new run on it gives a Ready_Area in which:

- every file is a complete Payload_File or a Batch_File that decompresses (when `.yaml.zst`) and parses as Requirement 5 requires, with no missing or trailing bytes;
- no Element of a Batch whose rename had not completed exists;
- every Batch_File whose rename completed is byte for byte as it was at the rename, unless its Journal_Line was not appended, in which case the collection removed it together with its Payload_Files;
- for each connection or Session, the presence of sequence number n > 0 implies the presence of n − 1.

After startup, the Tmp_Area holds no Staging_File of the killed run, every Journal_File of the killed run is unchanged and contains only complete Journal_Lines except for a final partial line in the newest, and the new run appended nothing to it. The new Journal_File's name sorts after every earlier one.

**Validates: Requirements 2.14, 7.4, 8.8, 9.3, 9.13, 9.14, 10.1, 10.2, 10.3, 10.4, 10.9, 11.3, 11.7**

### Property 24: A power loss at any call leaves complete files

*For any* workload and *for any* call index `n`, a `PowerLoss` crash image taken after `n` calls holds only complete Batch_Files and Payload_Files in the Ready_Area, and every Payload_File referenced by a present Batch_File is present. Restarting on it performs only the collection and the sweep, and lists no Ready_Area directory.

**Validates: Requirements 9.15, 10.6, 10.8, 10.9**

### Property 25: Startup collection deletes only what manifests name

*For any* Tmp_Area holding Landing_Manifests whose lines name existing and absent Ready_Area files, malformed paths, and paths with `..`, some ending without LF, plus other Staging_Files and non-Staging_File names, startup deletes exactly the existing files named by complete, well-formed lines, then every Staging_File. It leaves every other name in place, calls `read_dir` only on the Tmp_Area and the Journal_Directory, and never `read`s a Journal_File.

**Validates: Requirements 2.14, 7.4, 7.5, 9.13**

### Property 26: The journal lists exactly the landed Batch_Files

*For any* workload with injected journal append failures, every Journal_Line names a Batch_File that was in the Ready_Area when the line was appended, after its rename and directory flush. Lines appear in the order the renames completed, and each is one `write_all` of the complete line, issued from the journal task only. A file in the Ready_Area at the end of a graceful run has exactly one Journal_Line. When an append and its retry on a new Journal_File both fail, the Batch_File and its Payload_Files are gone from the Ready_Area. No `sync_all` is issued on a Journal_File, and Journal_Files hold nothing but Journal_Lines, each beginning with `ready/`.

**Validates: Requirements 9.4, 9.5, 9.6, 9.10, 9.11**

### Property 27: Journal_File names sort in creation order

*For any* set of existing Journal_File names, any clock reading (including one earlier than existing names), and any sequence of rotations and SIGHUP requests, each new Journal_File's name is the 26-character timestamp, `_`, the pid, and `.log`, and it sorts byte-wise after every name that existed when it was created. The writer appends only to files it created, only to the newest of them, and leaves every earlier file unchanged.

**Validates: Requirements 9.1, 9.2, 9.3, 9.7, 9.9**

### Property 28: Withdrawn

Withdrawn with Requirement 9 criterion 18. The rule it checked no longer exists, and the finality rule is checked by Property 29. The number stays so that the numbering of the other properties is stable.

### Property 29: The finality rule never calls a file final while the writer can append to it

*For any* workload with built-in rotation enabled or disabled, any sequence of SIGHUP requests, a shutdown or none, an external `rename` of the current Journal_File at an arbitrary point, and injected failures at every `(Op, nth)` pair on the Journal_File, the Consumer rule of Requirement 9 criterion 19 (a Journal_File is final exactly when a Journal_File with a later timestamp prefix exists), evaluated by a reference reader after every call of the run, holds that:

- A file that the reference reader classes as final receives no later `write_all`. In the call log, the handle of a Journal_File is dropped before the `create_new` of the next Journal_File, and no `write_all` goes to any Journal_File except the newest one created.
- The newest Journal_File is never classed as final, including after a Graceful_Shutdown.
- Between the rename and the handling of SIGHUP, the renamed file is not final, and it keeps receiving every Journal_Line in the order the renames of Batch_Files completed.
- After SIGHUP is handled, the new file exists with a later timestamp, the renamed file is final and unchanged afterwards, and the reference reader reads from the two files exactly the Journal_Lines the run appended, each once, in order, whatever name the renamed file has.
- Removing the renamed file before SIGHUP does not stop SIGHUP from creating the new Journal_File with a later timestamp, and later Journal_Lines reach that file.
- A failed Journal_Line append never changes the Batch_File renames and Journal_Lines of the run apart from moving the line to the replacement file.

**Validates: Requirements 9.7, 9.9, 9.11, 9.16, 9.17, 9.19, 11.9**

## Error Handling

| Condition | Where | Result |
|---|---|---|
| Invalid spool setting | `SpoolConfig::validate`, from `Settings::from_sources` | `invalid setting <setting> = "<value>": <reason>`, exit 2 (`EXIT_USAGE`), before the CA load and any listener |
| Spool parent missing, or a Spool entry is not a directory | startup steps 1 and 3 | `StartupError` naming the path and cause, exit 1 |
| Another process holds the lock | startup step 2 | `StartupError::AlreadyRunning` naming the Spool path, exit 1, nothing else touched |
| Tmp_Area and Ready_Area on different filesystems | startup step 4 | `StartupError::CrossDevice` naming both, exit 1 |
| Check file cannot be created or deleted | startup step 5 | `StartupError::CheckFile`, exit 1 |
| Journal_File cannot be created at startup | startup step 8 | `StartupError::Journal`, exit 1 |
| Abandoned Staging_File cannot be deleted | startup step 7 | `warn` log with path and cause, startup continues |
| Batch write, compression, `sync_all`, `create_dir`, or rename fails, or rename attempts are exhausted, or the destination name exists, or the host directory name is too long | Batch_Key task | "Failing a Batch". Proxying continues |
| Payload move fails | Batch_Key task, append step 1 | Record dropped, its moved Payload_Files deleted, `error` log with the Record_Identifier |
| Journal append fails twice | journal task | `error` log with path and cause, Batch failed and its files deleted from the Ready_Area |
| Journal append fails once | journal task | The failed file's handle is dropped, a new Journal_File is created, and the line is appended there |
| Replacement Journal_File cannot be created after rotation or SIGHUP | journal task | `error` log with path and cause, no current file, creation is tried again before the next Journal_Line |
| Spill_File cannot be created or written | `SpoolHandle::create_spill` and `SpillFile::write_all` return `io::Error` | The capture spec handles it (Requirement 5 criterion 7 of the http-capture spec) |
| Channel to the spool closed (writer task ended after a panic) | `SpoolHandle::append` | Record dropped with an `error` log. The Domain_Core denies `unwrap`, `expect`, and `panic` outside tests, as `mitm-http1` does, so this is not expected |

Error messages and log fields carry paths, identifiers, counts, and causes. They never carry payload bytes or header values (Requirement 5 criterion 5 of the foundation spec).

Exit statuses use the existing constants: `EXIT_USAGE` (2) for settings and `EXIT_FAILURE` (1) for startup failures. No new status is added. `CommandError` gains a `Spool(StartupError)` variant, mapped to 1.

## Testing Strategy

### Approach

- **Property tests** use `proptest`, with `ProptestConfig::with_cases(256)` for Properties 1 to 5, 12, 18 to 20, 22, 25, and 27. The kill-point sweeps (Properties 6 to 11, 13 to 17, 23, 24, 26, 29) run every call index of a generated workload inside one case, so they set 64 cases. Each file starts with a doc comment `Feature: mitm-logger-spool, Property N: <title>` and the `**Validates: Requirements ...**` line. Generators build valid Records directly, with no `prop_assume!`. Each test runs on a `current_thread` runtime.
- **Synthetic Records** (`tests/support/records.rs`) cover all twelve kinds, every optional key present and absent, UTF-8 and non-UTF-8 text and payloads (empty included), control characters, U+2028, U+FEFF, astral characters, repeated and mixed-case header names, and payloads above and below the Inline_Payload_Limit. A spilled payload is written through `SpoolHandle::create_spill`. No socket is opened (Requirement 11 criterion 1).
- **Doubles only**: every test in `mitm-spool` uses `MemFs` and `FakeClock`. No test in the crate names `mitm-fs`, `mitm-clock`, `std::fs`, or the system clock, which `domain-layering` and review check (Requirement 11 criterion 4).
- **Failure injection**: Property 8 enumerates each `(Op, nth)` pair that a generated workload reaches and fails it once with `MemFs::fail_on`.
- **Crash images**: Properties 23 and 24 use `MemFs::freeze_after` and `MemFs::crash_image`, then start a new `SpoolWriter` on the image. This is the in-memory form of killing the process at every call, as `testing-with-port-doubles.md` describes.
- **Journal finality checks**: Property 29 reads the `MemFs` call log and tree with a reference reader in `tests/support/journal_reader.rs` that implements the Consumer contract (ignore a final unterminated fragment, classify a file final only by a later timestamp prefix). The tests rename the current Journal_File with the Port's `rename_no_replace`, which keeps the inode, so the writer's open handle keeps appending to the renamed file, as it does on the real filesystem. The SIGHUP test calls `SpoolHandle::rotate_journal` and `flush_for_test`. Append failures are injected with `MemFs::fail_on(Op::Write, nth)` on the journal path, and kills with `freeze_after`.
- **Real kill**: `crates/mitm-logger/tests/spool_crash.rs` re-executes the test binary as a child with an environment variable that selects a kill point (before and after the Payload_File rename, before and after the Batch_File rename, and between the rename and the Journal_Line append). The child runs the Spool_Writer on `RealFileSystem` in a `tempfile` directory, through a wrapper `FileSystem` that, on the selected call, prints a kill-point marker to standard output and blocks forever. The kill points are `BeforePayloadRename`, `AfterPayloadRename`, `BeforeBatchRename`, `AfterBatchRename`, `BetweenRenameAndJournalLine`, and `JournalOpen`, and the child runs the libtest harness with `--exact crash_child_entry`, which does nothing unless the environment variable selects a point. The parent reads the marker (with a 60-second watchdog on the child) and kills the child with `Child::kill` (SIGKILL), which needs no `libc` call and no `unsafe` in the binary crate. The parent then starts a new Spool_Writer on the directory and checks the invariants of Requirement 10 criteria 1 to 4 and of Requirement 11 criterion 7, including that the earlier Journal_File is byte for byte unchanged. It lives in the binary crate because only that crate may use an Adapter.
- **Independent readers**: `tests/support/yaml12_saphyr.rs` uses `saphyr`, resolving scalars with the YAML 1.2 core schema, and `tests/support/yaml12_strict.rs` is a small strict reader written for the tests. Each is reduced to one common tree type. They share no scanner code. `tests/support/decode.rs` turns that tree back into a `Record`, and a test requires the two trees to be equal for every produced Batch_File. None of these is the emitter's own code. The emitter writes no `%YAML` directive (Requirement 5 criterion 1), and `saphyr` defaults to YAML 1.2 when no directive is present.
- **Strict subset reader**: `yaml12_strict.rs` handles exactly this subset of YAML 1.2: `---` document markers, block mappings and block sequences with two-space indentation, double-quoted scalars with exactly the escape table of Requirement 5 criterion 4, plain non-negative decimal integers in range, plain `true` and `false`, and plain lowercase keys of 1 to 64 characters that are not in the excluded list of Requirement 5 criterion 5. It returns an error, with the line number, for anything else: a directive, tag, anchor, alias, flow collection, null or `~`, a comment, a single-quoted or plain string value, an escape outside the table, a duplicate key, an excluded or non-lowercase key, a tab, a byte order mark, an out-of-range or signed or non-decimal integer, or wrong indentation. Its own unit tests (`tests/yaml12_strict.rs`) feed it one accepted example per construct and one rejected input per item of that list, and require that every Batch_File the emitter produces for the synthetic Records is accepted, so the reader checks the emitter's discipline as well as its output.
- **YAML-special header names and values**: header names and values are always string values of a `name` and a `value` entry (the reference Elements use this form, and the `http_exchange` reference Element carries the header names `yes`, `0o17`, and the empty string with the values `null`, `~`, and `12`), never mapping keys, so the key exclusion list of Requirement 5 criterion 5 cannot affect header coverage. The generator `yaml_special_headers` draws names and values from `yes`, `no`, `y`, `n`, `on`, `off`, `true`, `false`, `null`, `Null`, `~`, `0o17`, `0x1F`, `12`, `-3`, `1e3`, `.inf`, `.nan`, the empty string, whitespace-only strings, strings that start with `-`, `?`, `:`, `#`, `&`, `*`, `!`, `|`, `>`, `%`, `@`, or a backtick, strings with `: ` and ` #`, control characters, U+2028, U+FEFF, non-ASCII text, and non-UTF-8 bytes (written as base64 values).
- **Escape table**: a test in `crates/mitm-spool/tests/escape_table.rs` (not in `yaml/scalar.rs`, because the two readers live in `tests/support/`, and `mitm-spool::yaml` is a `pub` module so the test can call `escape`) runs every code point from U+0000 to U+10FFFF, excluding surrogates, through `escape`, and parses each result with both YAML 1.2 readers.
- **Reference Elements**: `tests/reference_elements.rs` checks that the fixture equals `element::to_node` output for the matching Records, that both YAML 1.2 readers parse it, and that the copies in `spool-format.md` and in this design.md equal the fixture byte for byte between their YAML fence markers (`spool_format_steering_copy_equals_the_fixture`, `design_copy_equals_the_fixture`).
- **Adapter tests**: `crates/mitm-fs/tests/examples.rs` tests `create_dir`, `rename_no_replace` (including `AlreadyExists` with the target unchanged and `NotFound`), `read_dir`, `try_lock_exclusive` from two handles, and `FileMeta::dev` against a `tempfile` directory. `crates/mitm-testkit/tests/doubles.rs` tests the new `MemFs` methods and helpers, with the same error kinds as the Adapter.
- **Binary tests**: `crates/mitm-logger/tests/spool_settings.rs` runs the binary with each invalid spool setting (exit 2) and with an unusable Spool path (exit 1), and `crates/mitm-logger/tests/spool_run.rs` starts `run` with a Spool path, sends SIGHUP and SIGTERM, and checks the Journal_Files (the first is unchanged once the second exists), an empty Tmp_Area, and exit 0. A second test in `spool_run.rs` needs a Batch_File, which a plain `run` does not write yet. It uses a test-only hook, `crates/mitm-logger/src/test_hook.rs`, compiled only under the `test-support` feature of `mitm-logger` (which enables `mitm-spool/test-support`) and turned on only by a self dev-dependency in `Cargo.toml`, so no default or release build contains it. When the environment variable `MITM_LOGGER_TEST_LAND_TRIGGER` names a path, the hook polls it and, each time the file exists, deletes it and appends one synthetic `session_close` Record; with `--batch-record-limit 1` that lands one Batch_File. The test renames the first Journal_File, lands a Batch_File and checks that the renamed file receives the Journal_Line, sends SIGHUP, lands another and checks that the new file receives that line and the renamed file nothing more (Requirement 9 criterion 9). `spool_crash.rs` also checks that the next run creates a Journal_File that sorts after the newest Journal_File of the killed child.

### Requirements coverage

| Criteria | Verified by |
|---|---|
| 1.1 | `examples_startup.rs::spool_root_holds_only_tmp_ready_journal_lock`, Property 23 |
| 1.2 | Property 6 |
| 1.3, 1.4, 1.5 | Property 1, Property 12 |
| 1.6, 1.7, 1.8, 1.9 | Property 2 |
| 1.10, 1.12, 1.13, 1.14, 1.15, 1.17 | Property 3, Property 12 |
| 1.11, 1.16 | Property 4 |
| 1.18, 1.19 | Property 5 |
| 2.1, 2.2 | Property 6 |
| 2.3, 2.4 | Property 8 |
| 2.5 | Property 10 |
| 2.6, 2.7 | Property 7 |
| 2.8 | Review of the public API: no consumption state or acknowledgement exists |
| 2.9 | `examples_batching.rs::writes_continue_with_thousands_of_files_and_no_consumer` |
| 2.10 | Property 4, Property 8 |
| 2.11 | `examples_startup.rs::creates_missing_dirs_0700_and_nothing_above_spool` |
| 2.12 | `examples_startup.rs::cross_device_spool_fails` |
| 2.13 | `examples_startup.rs::not_a_directory_and_check_file_failures` |
| 2.14 | Property 25, Property 23 |
| 2.15 | `examples_startup.rs::second_process_exits_without_touching_the_spool` (call log after the lock attempt is empty) |
| 2.16 | `examples_startup.rs::tree_contains_only_allowed_entries` (grammar check of every path after a mixed workload), Property 23 |
| 2.17 | `examples_startup.rs::no_spool_path_no_access` (empty call log) |
| 2.18 | Property 8 |
| 3.1, 3.2, 3.3, 3.4 | Property 10, Property 1 |
| 3.5, 3.6 | Property 11 |
| 4.1 | Property 12 |
| 4.2, 4.3, 4.4, 4.6, 4.8, 4.13 | Property 13, Property 14 |
| 4.5 | Property 17 |
| 4.7, 4.10 | Property 15 |
| 4.9 | Property 16 |
| 4.11 | `config.rs` unit test of the defaults |
| 4.12, 4.15 | Property 18, `spool_settings.rs` |
| 4.14 | `examples_batching.rs::element_is_written_before_next_record` (call log), plus the per-Element flush of `FrameWriter` |
| 5.1, 5.3, 5.4, 5.5, 5.13 | Property 19, escape-table unit test |
| 5.2, 5.6, 5.7, 5.9, 5.11, 5.12 | Property 20 |
| 5.8 | Withdrawn (no test) |
| 5.10 | Property 3 |
| 5.14 | `element.rs` unit test that every Element has `schema_version: 1`, and the schema version rule in `spool-format.md` |
| 5.15 | This design's schema and reference Elements, `spool-format.md`, `reference_elements.rs` |
| 6.1, 6.2, 6.3, 6.5 | Property 22 |
| 6.4 | `config.rs` unit test of the defaults |
| 6.6 | Property 8 (failures injected into `FrameWriter`) |
| 7.1, 7.2 | Property 6 |
| 7.3 | Property 4 |
| 7.4, 7.5 | Property 25 |
| 7.6 | Property 26 (Journal_Files hold only Journal_Lines) and Property 23 (the reader checks treat every Ready_Area file as complete without consulting a journal). Review: the Spool_Writer records nothing else about a finalized file |
| 7.7 | Property 17 |
| 8.1, 8.4 | Property 20, `examples_payload.rs::payload_many_times_the_limit` |
| 8.2, 8.3 | Property 5, Property 3 |
| 8.5 | Property 6 |
| 8.6 | Property 8 |
| 8.7 | Property 9 |
| 8.8 | Property 23 |
| 8.9 | Property 1, Property 7 |
| 8.10 | `examples_payload.rs::external_removal_does_not_stop_writing` |
| 9.1, 9.2, 9.3 | Property 27 |
| 9.4, 9.5, 9.6, 9.10, 9.11 | Property 26 |
| 9.7, 9.8 | Property 27, Property 14, `config.rs` default test |
| 9.9 | Property 27, Property 29, `spool_run.rs` (SIGHUP) |
| 9.12 | Property 6 |
| 9.13 | Property 25, Property 23 |
| 9.14 | Property 23 |
| 9.15 | Property 24 |
| 9.16 | Property 17 |
| 9.17 | `examples_journal.rs::old_journal_removed_externally`, Property 29 |
| 9.18 | Withdrawn, no test (Property 28 is withdrawn) |
| 9.19 | Property 29, `examples_journal.rs::newest_journal_is_never_final` |
| 10.1, 10.2, 10.3, 10.4 | Property 23, `spool_crash.rs` |
| 10.5, 10.7 | Property 6 |
| 10.6 | Property 24; removed earlier-attempt directories are skipped by the flush: `landing.rs::a_removed_earlier_attempt_directory_is_skipped_by_the_flush`, `landing.rs::a_removed_directory_on_the_landed_chain_still_fails_the_batch`, Property 10 |
| 10.8 | Property 24 |
| 10.9 | Property 23, Property 24 |
| 11.1 | All `mitm-spool` tests: synthetic Records only |
| 11.2 | Property 20 (two independent YAML 1.2 readers: `saphyr` and the strict subset reader, with the YAML-special header generator), `yaml12_strict.rs`, `reference_elements.rs` |
| 11.3 | `spool_crash.rs`, Property 23 |
| 11.4 | All `mitm-spool` tests: `MemFs` and `FakeClock` only |
| 11.5 | `examples_payload.rs::payload_many_times_the_limit` |
| 11.6 | `examples_startup.rs::earlier_staging_files_are_deleted`, Property 25 |
| 11.7 | `spool_crash.rs::kill_between_rename_and_journal_line`, Property 23 |
| 11.8 | CI: the commands of Requirement 1 criterion 10 of the foundation spec and `cargo xtask check` on all four runners |
| 11.9 | Property 29, `examples_journal.rs` |
| 11.10 | `spool_run.rs`, `spool_crash.rs::next_run_journal_sorts_after_killed_run` |

### Test locations

| Test | File |
|---|---|
| Properties 1, 2 | `crates/mitm-spool/tests/prop_layout.rs` |
| Properties 3, 4 | `crates/mitm-spool/tests/prop_identifiers.rs` (timestamp oracle in `crates/mitm-record/tests/` as well) |
| Property 5 | `crates/mitm-spool/tests/prop_modes.rs` |
| Properties 6, 7 | `crates/mitm-spool/tests/prop_staging.rs` |
| Properties 8, 9 | `crates/mitm-spool/tests/prop_failures.rs` |
| Properties 10, 11 | `crates/mitm-spool/tests/prop_time_buckets.rs` |
| Properties 12, 13, 14, 15, 16 | `crates/mitm-spool/tests/prop_batching.rs` |
| Property 17 | `crates/mitm-spool/tests/prop_shutdown.rs` |
| Property 18 | `crates/mitm-spool/src/config.rs` (`#[cfg(test)]` module) |
| Properties 19, 20 | `crates/mitm-spool/tests/prop_yaml.rs` |
| Property 22 | `crates/mitm-spool/tests/prop_compression.rs` |
| Properties 23, 24 | `crates/mitm-spool/tests/prop_crash.rs` |
| Property 25 | `crates/mitm-spool/tests/prop_startup.rs` |
| Properties 26, 27, 29 | `crates/mitm-spool/tests/prop_journal.rs` |
| Examples | `crates/mitm-spool/tests/examples_startup.rs`, `examples_batching.rs`, `examples_payload.rs`, `examples_journal.rs`, and `examples_runtime.rs` (one mixed workload from concurrent tasks on a multi-thread runtime) |
| Escape table | `crates/mitm-spool/tests/escape_table.rs` |
| Reference Elements | `crates/mitm-spool/tests/reference_elements.rs`, `tests/fixtures/reference-elements.yaml` |
| Harness checks | `crates/mitm-spool/tests/harness_smoke.rs` (log capture, spilled payload, journal reader, kill sweep), `yaml12_saphyr_smoke.rs` (the `saphyr` reader accepts and rejects what the emitter does and does not write), `decode.rs` (the Record decoder) |
| Support code | `crates/mitm-spool/tests/yaml12_strict.rs` (unit tests of the strict reader), `crates/mitm-spool/tests/support/` (`records.rs`, `workload.rs`, `yaml12_saphyr.rs`, `yaml12_strict.rs`, `decode.rs`, `crash.rs`, `journal_reader.rs`, `log_capture.rs`) |
| Timestamp oracle and identifiers | `crates/mitm-record/tests/prop_timestamp.rs`, `identifiers.rs` |
| Port doubles | `crates/mitm-testkit/src/mem_fs.rs`, `crates/mitm-testkit/tests/doubles.rs` |
| Adapter | `crates/mitm-fs/tests/examples.rs` |
| Real kill, settings, run | `crates/mitm-logger/tests/spool_crash.rs`, `spool_settings.rs`, `spool_run.rs` |

### Steering to write or update

Requirement 6 criteria 1 and 2 of the foundation spec and Requirement 5 criterion 15 of this spec call for these:

| Document | Category | Content |
|---|---|---|
| `spool-format.md` (new) | `project/` | The Spool layout and names, the identifier forms, the Journal_File format with the Consumer reading rules and the finality rule, the Element schema with value types, the reference Elements, and the schema version rule. Later specs add their keys here in the same change as this design's schema. Written with this design. |
| `crate-map.md` | `project/` | No crate is added. The `mitm-record` note changes: it may depend on the Ports crate for shared host types, and `NormalizedHost` is defined once in `mitm-ports`. Done with the reconciliation of the host type. The steering review task checks the `mitm-record` and `mitm-spool` roles against the code as built. |
| `ca-and-configuration.md` | `project/` | Rows for the spool settings. They are added when the settings exist in code, in the task that adds them, as its rule says. This design does not edit the table. |
| `glossary.md` | `project/` | Journal_File and Journal_Line amended with the newest-journal finality rule. Done with the requirements for Requirement 9 criterion 19. |
| `testing-with-port-doubles.md` | `practices/code-quality/` | The crash-image technique (`freeze_after`, `crash_image` for process and power loss), call-latency hooks with `on_call`, and the self-re-executing real-kill test. Added by the steering review task of this spec's tasks.md, against the code as built. |
| `hexagonal-ports-and-adapters.md` | `practices/code-quality/` | Review: long-running domain tasks use `tokio::spawn` and `Clock::sleep`, never `tokio::time`. Added by the steering review task. |
| `dependency-policy.md` | `practices/code-quality/` | Review: the test-only YAML 1.2 reader `saphyr` as an example of "test tooling", and `libc` in an Adapter for no-replace rename. Added by the steering review task. |

## Decisions

The maintainer settled the questions that were open while this design was written. They are recorded here so tasks.md and the code follow them.

1. **Second YAML 1.2 reader.** Requirement 11 criterion 2 asks for two independent YAML 1.2 readers in tests. `saphyr` 0.4.1 (with `saphyr-parser`, MIT OR Apache-2.0, safe Rust, YAML 1.2 core schema) is one. `ayaml` is dropped. The other is a small strict reader in `tests/support/yaml12_strict.rs` for the exact subset the emitter writes (Requirement 5 criteria 1 to 5), with its own unit tests, and it rejects everything outside that subset. `yaml-rust2`, `granit-parser`, `serde-saphyr`, and `marked-yaml` build on the same parser line as `saphyr`, and `serde_yaml_ng`, `serde_yml`, and `libyml` wrap libyaml, so none of them is used.
2. **Spool setting names and flags.** The keys under `[spool]` and the flags in "Settings", such as `--batch-age-limit` and `--compression`, are confirmed.
3. **Ownership of the Session batching setting.** The spool owns `spool.session_batching`, and `batch_key` applies it. The http-capture spec adds no setting.
4. **Per-Element zstd flush.** The encoder is flushed after every Element, which keeps no written Element in memory (Requirement 4 criterion 14) at some cost in compression ratio on Batches of many small Elements.
5. **Header names and the key exclusion list.** The key exclusion list of Requirement 5 criterion 5 stays as written. YAML 1.2 allows `y`, `n`, `yes`, `no`, `on`, `off`, `true`, `false`, and `null` as plain scalars, and a header name may be any of them. Header fields are therefore a sequence of mappings with `name` and `value` entries whose contents are double-quoted string values, never mapping keys, so header names and values are covered verbatim.
