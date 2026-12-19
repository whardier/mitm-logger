# Implementation Plan: MITM Logger Wire HTTP/1

## ⚠️ MANDATORY - READ BEFORE EVERY TASK ⚠️

**YOU MUST FOLLOW THESE RULES FOR EVERY TASK:**

1. **Shell Commands**: Use the session's shell tools on Linux with zsh, as `.kiro/steering/project/spec-execution.md` ("Task Generation Overrides") and `.kiro/steering/local/shell-command-compatibility.md` direct. Do not use `controlPwshProcess` or `executePwsh`. Begin every command with a single leading space (`.kiro/steering/local/shell-history-suppression.md`), and write scratch files to `tmp/<task-slug>/` (`.kiro/steering/local/prefer-tmp.md`).
2. **Gap Analysis**: Perform TWO gap analysis passes BEFORE marking any task complete.
3. **Show Your Work**: Gap analysis must be visible in your response.

If you skip any of these, you have violated the protocol.

---

## Overview

This plan builds `mitm-http1`, the HTTP/1.0 and HTTP/1.1 Passive_Parser, as a pure library on the Passive_Parser contract. It adds the event types, the head scanner, the framing decision, the body decoder, the two-direction `Parser` with request and response pairing, protocol switching, and end-of-input handling. It then adds a pretty printer for the round-trip property, the shared test model, all thirteen correctness properties, the example and RFC 9112 conformance tests, a `cargo-fuzz` target with a CI job, the steering review that Requirement 6 criterion 3 of the foundation spec requires, the README update, and the spec status update.

Source documents: `requirements.md` and `design.md` in this directory. Requirement and property numbers below refer to them. The foundation spec is complete, so `mitm-http1` exists as an empty crate with `#![forbid(unsafe_code)]`, `bytes` and `proptest` are in `[workspace.dependencies]`, and `cargo xtask check`, CI, and the trunk-based pull request workflow are in place.

Each branch carries one task or a small group of related tasks, starts from an up-to-date `main`, and becomes one pull request (`.kiro/steering/practices/workflows/trunk-based-development.md`). The agent opens a pull request only after the user agrees, and never merges it.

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
   - Each of the thirteen correctness properties of `design.md` is a required task with no `*`
   - The example, conformance, regression, and fuzz tests that the design's Testing Strategy names are required
   - This overrides the generic template line "property tests are optional for MVP", as `spec-execution.md` states
   - A task is optional (`*`) only when it adds tests beyond the design's properties and Requirement 3

6. **Follow the Rust steering rules and the Passive_Parser contract**
   - `.kiro/steering/code-formatting/languages/rust-formatting.md` and `.kiro/steering/project/passive-parser-contract.md`
   - No `unwrap()`, `expect()`, `panic!`, indexing, `unreachable!`, `todo!`, or `unimplemented!` outside test code
   - `Bytes::slice` panics on a bad range, so call it only through the checked helpers of `slice.rs`
   - Offsets and counters use `saturating_add` or `checked_*`
   - 4-space indentation, trailing commas, `Debug`, `Clone`, `PartialEq`, and `Eq` on data types

7. **Keep the crate pure**
   - `mitm-http1` depends on `bytes` only, and on `proptest` in test code
   - No `std::fs`, `std::net`, `std::time`, `std::thread`, `tokio`, or Denied_Crate, and no `async` method
   - `push` and `end` return no `Result` and produce no bytes for a peer

## Non-Requirements (What NOT to Build)

To maintain simplicity and focus, this implementation explicitly **DOES NOT** include:

❌ Any socket, file, clock, thread, or channel in `mitm-http1`
❌ Any wiring of the parser into the relay, the tap, or the Interceptor (relay and http-capture specs)
❌ Content-Encoding decoding, header redaction, Record building, or Exchange_Number assignment (http-capture spec)
❌ Parsing of HTTP/2, WebSocket frames, or Server-Sent Events (http2 and ws-sse specs)
❌ A shared parser trait crate (the contract is repeated per Wire_Crate)
❌ Any limit on header, body, or message size
❌ Attaching to a connection in the middle of a stream
❌ A new CLI command, flag, or setting
❌ A new `xtask` rule for Wire_Crates (the gap in design.md "Dependency rules" is handled by review)
❌ Any Denied_Crate anywhere in the dependency graph, including dev-dependencies and the `fuzz/` crate
❌ Abstractions "for future flexibility"

**System Characteristics:**

✅ A synchronous `Parser` with `push(direction, &[u8], &mut Vec<Event>)` and `end(direction, &mut Vec<Event>)`
✅ Events that own `bytes::Bytes` and report stream offsets
✅ One terminal state per direction, with anomaly events for deviations that leave the framing certain
✅ Deferral between the two directions, so each direction's events do not depend on interleaving
✅ Streamed bodies and a `buffered_bytes()` method that tests can bound
✅ Property tests, example tests, RFC 9112 conformance tests, regression tests, and a `cargo-fuzz` target run for 60 seconds in CI
✅ Steering and README that match the finished code

## Context7 MCP Usage (CRITICAL)

**Before writing ANY code that uses a library, query Context7 for current documentation.**

**Required libraries to query Context7 for:**

- `bytes` - `Bytes`, `BytesMut`, `Bytes::slice`, `Bytes::copy_from_slice`, `BytesMut::freeze`, `split_to`, and which calls panic
- `proptest` - strategies, `prop_compose!`, `proptest!`, `ProptestConfig::with_cases`, `prop_oneof!`, `Just`, `vec`, `sample::Index`, `prop_assert!`, and regression-file behavior
- `cargo-fuzz` and `libfuzzer-sys` - the `fuzz_target!` macro, structured input with `arbitrary`, `cargo fuzz run` and `-max_total_time`, and the `fuzz/Cargo.toml` layout

**Example Context7 queries:**

- "bytes Bytes slice panics out of range"
- "bytes BytesMut split_to freeze"
- "proptest ProptestConfig with_cases macro"
- "proptest strategy vec of tuples flat_map"
- "libfuzzer-sys fuzz_target macro arbitrary input"
- "cargo fuzz run max_total_time"

**Don't assume you know the API. Don't use outdated patterns. Check Context7 first.**

---

## Tasks

- [x] 1. Scaffold the crate and define the event types
  - [x] 1.1 Set up the manifest and the crate root
    - `crates/mitm-http1/Cargo.toml`: `bytes.workspace = true` under `[dependencies]`, `proptest.workspace = true` under `[dev-dependencies]`
    - `src/lib.rs`: keep `#![forbid(unsafe_code)]` as the first line, add the design's lint block (`deny` of `unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `unreachable`, `todo`, `unimplemented`, and the `cfg_attr(test, allow(...))` line), the module declarations of the design's crate layout (`event`, `parser`, `head`, `body`, `framing`, `print`, `token`, `slice`), and the public re-exports
    - Create each module file with a doc comment so the crate builds
    - Run `cargo build -p mitm-http1`, `cargo clippy -p mitm-http1 --all-targets -- -D warnings`, and `cargo xtask check`
    - _Requirements: 1.2, 1.3, 1.8_
  - [x] 1.2 Implement `slice.rs` and `token.rs`
    - `slice.rs`: checked helpers that return `Option<Bytes>` or `Option<&[u8]>` for a range of `Bytes`, `BytesMut`, and slices, so no code calls `Bytes::slice` or indexes directly
    - `token.rs`: byte classes for RFC 9110 `tchar`, `field-vchar`, obs-text (0x80 to 0xFF), SP, HTAB, VCHAR, CTL, hex digits, and decimal digits
    - _Requirements: 1.8_
  - [x] 1.3 Implement `event.rs`
    - `Direction`, `MessageRef`, `Version`, `Field`, `RequestHead`, `ResponseHead`, `BodyFraming`, `BodyStart`, `BodyData`, `BodyEnd`, `IncompleteBody`, `IncompleteHead`, `Upgrade`, `Tunnel`, `Anomaly`, `AnomalyKind`, `ParseError`, `ErrorKind`, `Event`, and `DirectionState`, with the fields and derives the design lists
    - `Event::direction()` with `Upgrade` and `Tunnel` reporting `ServerToClient`
    - Doc comments that state the offset convention (stream offset of the first byte involved)
    - _Requirements: 1.1, 1.4, 1.7, 1.10, 1.11, 2.1, 2.2, 2.7, 2.8, 2.12_
  - [x]* 1.4 Write unit tests for the byte classes, the checked slice helpers, and `Event::direction`
    - Cover empty, boundary, and out-of-range inputs
    - _Requirements: 1.8_

- [x] 2. Implement the head scanner
  - [x] 2.1 Implement lines, line endings, and start lines in `head.rs`
    - `HeadScanner` holds the current line in a `BytesMut` and accepts input split at any byte, including between CR and LF
    - Line endings: CRLF, bare LF (`BareLineFeed` anomaly at the LF), and a CR not followed by LF (`InvalidLineEnding` error at the CR)
    - Request line: `method SP target SP version`, with `InvalidRequestLine` and `InvalidVersion` at the first offending byte
    - Status line: `version SP three digits`, optional `SP reason`, with `InvalidStatusLine`, `InvalidVersion`, and the `MissingReasonPhrase` anomaly that leaves `reason` empty
    - `LeadingEmptyLine` anomaly, one per empty line before a request line
    - Keep the head bytes in one buffer that is frozen at the blank line into `raw`, and make `method`, `target`, and `reason` slices of it
    - Every offset is a stream offset that counts bytes of the direction from 0
    - _Requirements: 1.1, 1.4, 1.11, 2.1, 2.2, 2.11, 2.13_
  - [x] 2.2 Implement field lines, folding, and head completion in `head.rs`
    - Field name is every byte before the colon as received and must be `tchar` bytes plus any whitespace before the colon, with `InvalidFieldLine` for no colon, an empty or non-token name, and a continuation line with no field before it
    - `WhitespaceBeforeColon` anomaly for an ordinary field, and a flag on the field that `choose_framing` uses to raise `AmbiguousFramingField` when the trimmed name is `content-length` or `transfer-encoding` (case-insensitive)
    - Obsolete line folding: `ObsoleteLineFolding` anomaly at the first byte of the continuation, the parsed value joins the fold with one SP, and `raw` keeps the original bytes
    - Field values: trim optional whitespace, one `InvalidFieldValueOctet` anomaly per field at the first disallowed byte, and keep that byte in `raw` and in the value
    - Finish the head at the empty line and build `RequestHead` or `ResponseHead` with `raw`, `offset`, and `fields` in received order with case and repeats unchanged
    - A trailer mode that reuses the scanner for the Trailer block of a chunked body and returns `Vec<Field>`
    - _Requirements: 1.4, 1.7, 1.11, 2.1, 2.2, 2.4, 2.11, 2.13_
  - [x]* 2.3 Write unit tests for the head scanner
    - One example per anomaly kind and per head error kind, each pushed whole and one byte at a time, checking kind, offset, and `raw`
    - _Requirements: 1.4, 1.11, 2.13_

- [x] 3. Implement the framing decision
  - [x] 3.1 Implement `choose_framing` in `framing.rs`
    - Follow the design's order: no body for a response to HEAD, 1xx, 204, 304, and a 2xx to CONNECT, then Transfer-Encoding (HTTP/1.0 is `AmbiguousFramingField`, chunked, request without chunked is `UnsupportedTransferEncoding`, response without chunked is `UntilClose` with `ContentLengthIgnored`), then Content-Length, then neither header
    - Content-Length parsing: `InvalidContentLength` for empty, non-digit, or a value above `u64::MAX`, `ConflictingContentLength` for differing values, `RepeatedContentLength` anomaly for equal repeats
    - A message that can have a body and has both framing headers is `ContentLengthWithChunked`, and the same combination or a Content-Length conflict on a message that never has a body is the `ConflictingFramingHeaders` anomaly with framing `None`
    - A request never gets `UntilClose`
    - Return the framing together with the anomalies and the offsets the design lists
    - _Requirements: 1.11, 2.3, 2.9, 2.10_
  - [x]* 3.2 Write unit tests for `choose_framing`
    - A table of method, status, and header combinations from the design, including the HTTP/1.0 cases
    - _Requirements: 2.3, 2.9_

- [x] 4. Implement the body decoder
  - [x] 4.1 Implement the `None`, `Fixed`, and `UntilClose` decoders in `body.rs`
    - `Fixed` copies at most the remaining bytes of each slice into one `BodyData` and returns the offset where the next head starts
    - `UntilClose` emits `BodyData` for all input and ends only at `end`
    - No decoder holds body bytes between calls
    - _Requirements: 1.6, 2.3, 2.10, 2.12_
  - [x] 4.2 Implement the chunked decoder in `body.rs`
    - `ChunkState` as in the design: chunk-size line, ignored extension after a validity check, chunk data emitted as it arrives, the line ending after the data, the last chunk, and the Trailer block through the `HeadScanner` trailer mode
    - `InvalidChunkSize`, `ChunkSizeOverflow` (checked before each digit is added, so no overflowing value is computed), and `InvalidChunkFraming` at the first offending byte
    - `BareLineFeed` applies to chunk lines and Trailer lines, and trailer anomalies precede `BodyEnd`
    - `BodyEnd` carries the trailers in received order
    - _Requirements: 1.6, 1.11, 2.4_
  - [x]* 4.3 Write unit tests for the body decoders
    - Chunk sizes at 0, 1, `u64::MAX`, and one more, extensions, bare LF lines, and trailers, each split at every byte position
    - _Requirements: 2.4_

- [x] 5. Implement the two-direction `Parser`
  - [x] 5.1 Implement the per-direction processing loop in `parser.rs`
    - `Parser`, `Side`, and `Phase` as in the design, `new`, `push`, `state`, and `buffered_bytes`
    - Processing loop: `Head` runs the scanner, builds the head event, calls `choose_framing`, and emits `BodyStart`; `Body` runs the decoder and emits `BodyData` and `BodyEnd`; bytes after the end of a message start the next head in the same call
    - Request direction in full: `RequestInfo` queue with `MethodClass` (`HEAD` and `CONNECT` compared case-sensitively), `upgrade` protocols, `end_offset`, ordinals, and `BodyEnd` at once for framing `None`
    - An error event moves that direction to `Terminal` and drops later input; the other direction is unaffected
    - Checked arithmetic everywhere, with `Internal` as the failure result
    - _Requirements: 1.1, 1.2, 1.3, 1.4, 1.6, 1.8, 2.1, 2.3, 2.4, 2.5_
  - [x] 5.2 Implement response heads, pairing, and gates in `parser.rs`
    - Response direction: `Interim` events that do not advance the ordinal, `ResponseHead`, and `choose_framing` against the paired `RequestInfo`
    - `Gate::RequestHead`, the `deferred` buffer, and `settle` that runs until nothing changes after every `push` and `end`
    - A gate is met when its condition holds or the other direction is closed; `ResponseWithoutRequest` anomaly when the request direction closed with no request `n`
    - Pairing in order for pipelined requests
    - _Requirements: 1.10, 2.2, 2.3, 2.5, 2.6_
  - [x] 5.3 Implement protocol switching in `parser.rs`
    - `Gate::RequestEnd` for 101 and CONNECT 2xx, and `Gate::Outcome` on the request direction after a request that carries CONNECT or Upgrade
    - `Upgrade` (with `UnsolicitedUpgrade` anomaly first when the request had no Upgrade header) and `Tunnel` events with `request_offset` and `response_offset`
    - Both directions become `Switched`, every deferred byte is dropped, and every gate is cleared
    - A non-2xx response to CONNECT and a non-101 response to an Upgrade request are ordinary responses
    - _Requirements: 1.10, 2.7, 2.8_
  - [x] 5.4 Implement `end` in `parser.rs`
    - `IncompleteHead` for the end inside a head, `IncompleteBody` with `received` for any decoder except `UntilClose`, and `BodyEnd` with no trailers for `UntilClose`
    - `end` runs `settle` so a gate that waited on the closed direction is released, and a second `end` for the same direction does nothing
    - `DirectionState::Ended` once everything pushed has been processed
    - _Requirements: 1.4, 2.10, 2.12_
  - [x] 5.5 Write a unit test for the `Internal` error path
    - Corrupt the counters of a `Side` deliberately inside `parser.rs` test code, and check that `push` emits one `Error(Internal)`, the direction is `Terminal`, and nothing panics
    - _Requirements: 1.4, 1.8_

- [x] 6. Implement the pretty printer
  - [x] 6.1 Implement `print.rs`
    - `HeadView`, `print_head`, `print_chunk`, and `print_trailer` as in the design, with CRLF line endings, no folding, and fields in received order
    - Re-export them from `lib.rs`
    - _Requirements: 1.9_
  - [x]* 6.2 Write unit tests for the printer
    - Fixed examples of a request, a response, a chunk, and a Trailer block
    - _Requirements: 1.9_

- [x] 7. Checkpoint - core parser builds and passes the CI commands
  - Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo xtask check`
  - Ensure all tests pass, ask the user if questions arise.

- [x] 8. Build the shared test support
  - [x] 8.1 Write `crates/mitm-http1/tests/support/mod.rs`
    - A structured `Message` model (head, fields, body or chunk list, trailers) and a wire writer with options for line ending, folding, and each injectable deviation
    - Expected-event computation from a `Message` directly, so no second parser is the oracle
    - `proptest` strategies that build only valid shapes (valid token names, valid values, valid chunk sizes and payloads) and never filter arbitrary strings
    - A runner that feeds one `Parser` from a split plan and from an interleaving plan, and `canonical(events)` that merges consecutive `BodyData` events of one message
    - _Requirements: 1.1, 1.9, 1.10, 3.1_
  - [x] 8.2 Write unit tests for `canonical` and the wire writer in `support/mod.rs`
    - Fixed examples, run before any property uses them, as the design requires
    - _Requirements: 3.1_

- [x] 9. Write the correctness property tests
  - [x] 9.1 Write property test for split invariance
    - **Property 1: Split invariance**
    - File `tests/prop_split_invariance.rs`, 256 cases, doc comment `Feature: mitm-logger-wire-http1, Property 1: Split invariance`
    - **Validates: Requirements 1.1, 3.1**
  - [x] 9.2 Write property test for interleaving invariance
    - **Property 2: Interleaving invariance**
    - File `tests/prop_interleaving.rs`, 256 cases, including request and response heads that need deferral
    - **Validates: Requirements 1.10, 3.1**
  - [x] 9.3 Write property test for pipelined pairing
    - **Property 3: Pipelined responses pair with their requests in order**
    - File `tests/prop_pairing.rs`, including `Upgrade` and `Tunnel` ordinals
    - **Validates: Requirements 2.5**
  - [x] 9.4 Write property test for round-trip reconstruction
    - **Property 4: Round-trip reconstruction of message structure**
    - File `tests/prop_roundtrip.rs`, 128 cases, parse, print, reparse, and compare structure without `raw` and offsets
    - **Validates: Requirements 1.9**
  - [x] 9.5 Write property test for header field capture
    - **Property 5: Header fields are captured in received order, case, and repetition, independent of folding and line-ending style**
    - File `tests/prop_fields.rs`
    - **Validates: Requirements 1.7, 2.1, 2.2, 2.11**
  - [x] 9.6 Write property test for body length determination
    - **Property 6: Body length is determined per RFC 9112 section 6**
    - File `tests/prop_framing.rs`, against the reference table of RFC 9112 sections 6.1 to 6.3
    - **Validates: Requirements 2.3**
  - [x] 9.7 Write property test for chunked bodies and trailers
    - **Property 7: Chunked bodies are de-framed and Trailer fields are captured**
    - File `tests/prop_framing.rs` (chunked body case)
    - **Validates: Requirements 2.4**
  - [x] 9.8 Write property test for terminal errors
    - **Property 8: An error event ends the direction, names the first offending byte, and silences further input**
    - File `tests/prop_never_panics.rs`, with the shared terminal-state assertion helper, and a check that the other direction keeps producing events
    - **Validates: Requirements 1.4, 1.5**
  - [x] 9.9 Write property test that the parser never panics
    - **Property 9: The parser never panics**
    - File `tests/prop_never_panics.rs`, 256 cases over arbitrary bytes, arbitrary splits, both directions, and interspersed `end` calls
    - **Validates: Requirements 1.8**
  - [x] 9.10 Write property test for anomalies
    - **Property 10: Tolerated deviations are reported as anomalies that preserve the original bytes, and parsing continues**
    - File `tests/prop_anomalies.rs`, 256 cases, parameterized over every injectable `AnomalyKind`
    - **Validates: Requirements 1.11, 2.11, 2.13**
  - [x] 9.11 Write property test for framing conflicts
    - **Property 11: Conflicting Content-Length and Transfer-Encoding on a body-bearing message is a terminal error**
    - File `tests/prop_framing_errors.rs`, with the no-body counterpart that yields `ConflictingFramingHeaders`
    - **Validates: Requirements 2.9, 1.11**
  - [x] 9.12 Write property test for bounded buffering
    - **Property 12: Buffered memory is bounded by undelivered input, not by message size**
    - File `tests/prop_memory.rs`, asserting `buffered_bytes()` during the head and after the body starts
    - **Validates: Requirements 1.6**
  - [x] 9.13 Write property test for truncated input
    - **Property 13: Incomplete input at connection end is reported with the bytes received**
    - File `tests/prop_truncation.rs`, covering `ContentLength`, `Chunked`, and an end inside a head
    - **Validates: Requirements 2.12**

- [x] 10. Write the example, conformance, and regression tests
  - [x] 10.1 Write `tests/examples.rs`
    - `interim_response_then_final` (a 103 then a 200), `upgrade_to_websocket` (a 101 naming `websocket`), `connect_tunnel` (a 2xx to CONNECT), and `http10_closes_after_one_response`
    - _Requirements: 2.6, 2.7, 2.8, 2.10_
  - [x] 10.2 Write `tests/conformance.rs` and the vector files
    - Store the RFC 9112 message examples and the chunked example of section 7.1.3 as files in `tests/vectors/`, and assert the exact field values, reason phrases, framing, and chunk payloads that the RFC text gives
    - A conformance oracle is written inside the Workspace and is never a Denied_Crate
    - _Requirements: 2.1, 2.2, 2.4_
  - [x] 10.3 Write `tests/regressions.rs` and its seed files
    - One `#[test]` that replays every `tests/regressions/*.bin` file into one direction and asserts no panic and a well-formed sequence (every `BodyStart` is closed by `BodyEnd` or `IncompleteBody`, or the direction ends in `Error`)
    - Add hand-written seeds: a TLS ClientHello sent to the request direction, a lone CR, and a chunk size that overflows `u64`
    - _Requirements: 1.8, 3.2_

- [x] 11. Add the fuzz target and the CI job
  - [x] 11.1 Create the `fuzz/` crate and the `http1` target
    - `fuzz/Cargo.toml` with its own `[workspace]`, `mitm-http1` by path, and `libfuzzer-sys` as test tooling; pin its version in this file, because the fuzz crate is outside the Workspace and cannot inherit from it, and confirm it fits the "test tooling" purpose of `dependency-policy.md`
    - `fuzz/fuzz_targets/http1.rs`: derive the cut point and the interleaving from the input itself, feed one `Parser`, call `end`, and assert the invariants of `design.md`: `push` and `end` return, `buffered_bytes()` stays within the Property 12 bound, and no event follows an `Error` from that direction
    - Commit `fuzz/Cargo.lock`, and add `fuzz/target/` and `fuzz/artifacts/` to `.gitignore`
    - _Requirements: 1.8, 3.2_
  - [x] 11.2 Seed the corpus and run the target
    - Copy the conformance vectors and the regression files into `fuzz/corpus/http1/`
    - Run `cargo fuzz run http1 -- -max_total_time=60` from `fuzz/` if `cargo-fuzz` and a nightly toolchain are installed, add every finding to `tests/regressions/` as a `.bin` file, and fix the parser; if they are not installed, report that and leave the CI job to run it
    - _Requirements: 1.8, 3.2_
  - [x] 11.3 Add the `fuzz` job to `.github/workflows/ci.yml`
    - One Linux runner, nightly toolchain, `cargo install cargo-fuzz`, and `cargo fuzz run http1 -- -max_total_time=60` with the existing pull request and `main` triggers; the four-runner `ci` matrix is unchanged
    - Fail the job on any panic, hang, or out-of-memory result
    - _Requirements: 3.2, 3.3_

- [x] 12. Checkpoint - tests, fuzz target, and the CI command set
  - Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo xtask check`, and confirm every test file of the design's Test locations table exists and runs
  - Ensure all tests pass, ask the user if questions arise.

- [x] 13. Review and update the Development_Steering and the Testing_Steering
  - [x] 13.1 Review `passive-parser-contract.md` against the finished code
    - Check each of its thirteen rules against `crates/mitm-http1/src` (the `push` and `end` shape, owned `Bytes`, per-direction terminal state, anomaly versus error, offsets, streaming, lint block, `buffered_bytes()`, and the tests)
    - Correct the Enforcement section, which says `cargo xtask check` already checks a Wire_Crate's dependency graph; it checks only `forbid-unsafe` and `instant-now-only-in-clock` for a Wire_Crate
    - Replace the example snippets with the code as built, and record any amendment under `spec-execution.md` ("Specs That Are Expected to Evolve")
    - _Requirements: 1.1, 1.2, 1.3, 1.4, 1.6, 1.8, 1.10, 1.11_
  - [x] 13.2 Update `testing-with-port-doubles.md`
    - Replace "No target exists yet; the wire specs add them" with the real `fuzz/` layout and target name, and add the shared-model pattern (generate a structured message, derive the expected events from it, no second parser as oracle) and the split and interleaving invariance technique, each with a before-and-after example from `crates/mitm-http1`
    - _Requirements: 3.1, 3.2_
  - [x] 13.3 Review the remaining Development_Steering and Testing_Steering
    - Read `crate-map.md`, `glossary.md`, `dependency-policy.md`, `hexagonal-ports-and-adapters.md`, `error-handling-standards.md`, and `workspace-crates.md` against the finished crate, and correct any rule the code shows to be wrong, incomplete, or contradictory, in the same change
    - State in the report which documents were reviewed and which changed
    - _Requirements: 1.1, 1.2, 3.3_

- [x] 14. Update the README
  - [x] 14.1 Update `README.md` as `readme-upkeep.md` requires
    - Spec status table: wire-http1 tasks column matches the Current State line of `spec-execution.md`
    - "What is built today": add the HTTP/1.x passive parser as a library that is not wired into any listener, and change "HTTP/1.x parsing: wire-http1 spec" in the planned list to wiring by the relay and http-capture specs
    - "Workspace layout": add `mitm-http1` to the crates that have code
    - "Build and test": add the fuzz command and the CI `fuzz` job
    - This spec adds no command, flag, setting, file an operator sees, or exit status, so those sections do not change
    - _Requirements: 3.3_
  - [x] 14.2 Check the README against the code
    - Run every command that the change added or touched and confirm its output and exit status, read each crate name and path against `Cargo.toml` and `crates/`, and say so in the report if the README was already wrong somewhere and was fixed
    - _Requirements: 3.3_

- [x] 15. Sync the spec and record its state
  - [x] 15.1 Sync `design.md` to the code as built
    - Update names, structure, and techniques that the implementation chose differently, without changing behavior; do not edit `requirements.md`
    - Re-read Requirement 3 and confirm that each criterion still names a test that exists
    - _Requirements: 3.1, 3.2, 3.3_
  - [x] 15.2 Update the spec status
    - Change the wire-http1 line of Current State in `.kiro/steering/project/spec-execution.md` to say tasks.md is complete, with the count of checked tasks, set "Last updated", and mirror it in the `README.md` spec status table
    - Leave every other spec's line unchanged
    - _Requirements: 3.3_

- [x] 16. Final checkpoint
  - Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo xtask check`, and confirm the CI `fuzz` job passed on the pull request
  - Ensure every test passes, and ask the user if questions arise.

## Amendments

- [x] A1. Record whitespace before the colon as received, without ending the direction
  - [x] A1.1 In `framing.rs`, `head.rs`, and `parser.rs`, treat a `Content-Length` or `Transfer-Encoding` field with whitespace before the colon as that framing field (name compared after trimming, as lenient servers do), emit one `WhitespaceBeforeColon` anomaly per such field at the first whitespace byte, and no longer end the direction with `AmbiguousFramingField` on body-bearing messages; keep `AmbiguousFramingField` for Transfer-Encoding in HTTP/1.0; keep the field bytes in `raw` and in the event's fields as received
    - The parser records what was transmitted and does not correct it; the original header bytes are kept for later YAML storage
    - _Requirements: 1.11, 2.9, 2.13_
  - [x] A1.2 Update the unit tests, the table tests, the regression seeds, the affected property tests, `design.md`, and `passive-parser-contract.md`; confirm Requirement 2 criterion 13 needs no wording change
    - _Requirements: 2.13_
  - [x] A1.3 Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo xtask check`, and a 30 second fuzz run against a corpus copy

## Notes

- Tasks within one wave of the dependency graph below do not depend on each other. Execute waves in order.
- Tasks that write to the same file sit in different waves: `head.rs` (2.1, 2.2, 2.3), `body.rs` (4.1, 4.2, 4.3), `parser.rs` (5.1 to 5.5), `tests/support/mod.rs` (8.1, 8.2), `tests/prop_framing.rs` (9.6, 9.7), and `tests/prop_never_panics.rs` (9.8, 9.9).
- Checkpoints 7, 12, and 16 are leaf tasks that run the CI command set. They never edit code except to fix a failure they report.
- Tasks marked with `*` are optional unit tests beyond the design's properties. Every property, example, conformance, regression, and fuzz task is required.
- Property 8 covers Requirement 1 criterion 5 only through the API shape: `push` and `end` return no `Result`, so a caller cannot stop relaying because a parser stopped. The Interceptor's behavior is tested in the relay spec.

## Task Dependency Graph

```json
{
  "waves": [
    { "id": 0, "tasks": ["1.1"] },
    { "id": 1, "tasks": ["1.2", "1.3"] },
    { "id": 2, "tasks": ["1.4", "2.1", "3.1", "4.1", "6.1"] },
    { "id": 3, "tasks": ["2.2", "3.2", "6.2"] },
    { "id": 4, "tasks": ["2.3", "4.2"] },
    { "id": 5, "tasks": ["4.3", "5.1"] },
    { "id": 6, "tasks": ["5.2"] },
    { "id": 7, "tasks": ["5.3"] },
    { "id": 8, "tasks": ["5.4"] },
    { "id": 9, "tasks": ["5.5"] },
    { "id": 10, "tasks": ["7"] },
    { "id": 11, "tasks": ["8.1"] },
    { "id": 12, "tasks": ["8.2"] },
    { "id": 13, "tasks": ["9.1", "9.2", "9.3", "9.4", "9.5", "9.6", "9.8", "9.10", "9.11", "9.12", "9.13", "10.1", "10.2", "10.3", "11.1", "11.3"] },
    { "id": 14, "tasks": ["9.7", "9.9", "11.2"] },
    { "id": 15, "tasks": ["12"] },
    { "id": 16, "tasks": ["13.1", "13.2", "13.3", "14.1"] },
    { "id": 17, "tasks": ["14.2", "15.1"] },
    { "id": 18, "tasks": ["15.2"] },
    { "id": 19, "tasks": ["16"] }
  ]
}
```
