---
title: Passive Parser Contract
description: "States the push/end shape, event ownership, per-direction terminal state, and anomaly-versus-error rule that every Wire_Crate parser follows"
category: project
tags:
inclusion: always
applicableTo:
version: 1.1.2
---

## Core Principle

**A Passive_Parser only ever turns bytes it is shown into events, and it can never stop the bytes themselves from reaching their peer.** A parsing bug in a Wire_Crate is then a reporting bug, not a relay bug: the Byte_Exact_Relay never depends on whether a parser understood what it saw. Every Wire_Crate repeats this shape; there is no shared trait crate, because a shared crate would be a second dependency of every parser and a Wire_Crate may depend on `bytes` only.

This document is written against `mitm-http1`, the first parser built to it, and is updated in the same change as any later spec (`ws-sse`, `http2`) that finds the contract wrong or incomplete, together with the matching fix to `mitm-http1`, per the amendment rule of `spec-execution.md`.

## RULES

You MUST follow these rules when writing or changing a Wire_Crate:

1. You MUST give every Wire_Crate parser a `push(&mut self, direction, input: &[u8], out: &mut Vec<Event>)` method and an `end(&mut self, direction, out: &mut Vec<Event>)` method, both returning `()`, and no other way to feed it bytes. `push` appends to `out` and never clears it. `end` marks a direction's input as final, and a second `end` for the same direction does nothing. A parser MAY also expose read-only accessors such as `state(direction)` and `buffered_bytes()`, which are for reporting and tests and are never needed before relaying.
1. You MUST NOT give a parser type a field that names a socket, a file, a clock, or a channel, and MUST NOT give it an `async` method.
1. You MUST NOT give a parser method a return type or a side channel that carries bytes meant for a peer. The only output is the `Event` list appended to `out`.
1. You MUST make every event own its data as `bytes::Bytes`, so an event outlives the input slice that produced it. A head event slices its `raw` bytes and its fields from a buffer the parser froze itself. A body event copies its bytes out of the input slice (`Bytes::copy_from_slice`), because the parser does not keep body bytes.
1. You MUST hold terminal state per direction, not per parser. One direction's error MUST NOT silence the other direction's events, because Requirement 1 criterion 10 requires the same per-direction events whatever the interleaving of the two directions' input. A direction that is `Terminal` or `Switched` counts as closed for the other direction's gates, so the other direction never waits on it. When a protocol switch (`Upgrade` or `Tunnel`) stops parsing, the parser MUST move both directions to `Switched`, drop every held byte, and clear every gate, except that a direction that already reported an `Error` MUST stay `Terminal`, so that its error is not hidden by a later switch. A switch response whose own framing is an error emits that `Error`, ends only its own direction, and does not switch the other.
1. You MUST emit exactly one `Anomaly` event per deviation, carrying the direction, the ordinal of its message, the `AnomalyKind`, and the stream offset of the first deviating byte, for an input that deviates from the protocol but still leaves the current message's framing certain, and MUST continue parsing afterward. Two deviations are two `Anomaly` events.
1. You MUST emit exactly one error event, carrying the direction, the `ErrorKind`, and the stream offset of the first offending byte, only when the input leaves the framing of the current message undeterminable, and MUST then enter that direction's terminal state and ignore further input and `end` for it. An error event replaces the body events of that message. For a request, it also replaces the `RequestHead`, because the request framing is decided before the head is reported. For a response, the `ResponseHead` is emitted first and the `Error` follows it, because the response framing needs the paired request and is decided after the head is complete. A violation inside the parser itself is reported as `ErrorKind::Internal` and ends the direction the same way, instead of panicking.
1. You MUST keep the bytes of a deviating head exactly as received, in the head event's `raw` field, including the deviating bytes themselves. An `Anomaly` event carries an offset into that stream, not a copy of the bytes. Parsed fields may be normalized only as `Field` documents (for example, obsolete line folding joins lines with one SP in `value`), and the original line breaks stay in `raw`.
1. You MUST buffer only what is needed to complete the current line, header block, chunked-body trailer block, or frame header, plus the input a direction holds behind a gate while it waits for the other direction, and MUST emit body or payload bytes as they arrive instead of accumulating a whole body or message. Buffered bytes never exceed the bytes pushed and not yet delivered in events.
1. You MUST declare `#![forbid(unsafe_code)]` at the crate root and deny the clippy lints `unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `unreachable`, `todo`, and `unimplemented` there, so that no input can panic the parser. Only `unwrap_used`, `expect_used`, and `indexing_slicing` are allowed back in test code, with `#![cfg_attr(test, allow(...))]`. Arithmetic on offsets uses checked or saturating operations.
1. You MUST expose a `buffered_bytes()` method (or equivalent) so a property test and the fuzz target can assert the bound of rule 9 directly instead of inferring it from timing.
1. You MUST NOT make the Interceptor, or any caller, branch on a parser's terminal state before it continues relaying. A parser's `Result`-free API is what makes this automatic: there is no error for a caller to propagate before forwarding bytes.
1. You MUST test split invariance and interleaving invariance as `proptest` properties: the canonicalized event sequence (merging consecutive body-data events of one message) must not depend on how input is sliced into `push` calls or on the relative order of the two directions' calls and `end` calls. `mitm-http1` has these in `tests/prop_split_invariance.rs` and `tests/prop_interleaving.rs`, and the memory bound in `tests/prop_memory.rs`.
1. You MUST give every Wire_Crate a `cargo-fuzz` target under `fuzz/fuzz_targets/` that derives the interleaving from the input, and that asserts that `push` and `end` return, that `buffered_bytes()` stays within the bytes pushed, and that no event of a direction follows its `Error`. `mitm-http1` has `fuzz/fuzz_targets/http1.rs`, run by CI as `cargo fuzz run http1`. A failure that fuzzing finds becomes a unit test beside the code, as `switch_keeps_a_direction_that_already_failed_terminal` in `parser.rs` did.

## Why Anomaly and Error Are Different Events

The two matter because they lead to opposite outcomes for the rest of the connection. An `Anomaly` is swallowed by the capture layer as a note and parsing continues; an error event ends capture of that direction for good. Getting the line wrong in either direction breaks something real:

- Treating a determinable deviation as an error throws away a whole connection's capture over something as harmless as a bare LF line ending, which real servers send.
- Treating an undeterminable deviation (conflicting Content-Length values, or Content-Length together with chunked Transfer-Encoding) as a mere anomaly means the parser has to guess the body length. A wrong guess desynchronizes every later message on the connection, producing garbage events instead of merely incomplete ones.

The rule that decides which is which: if the parser can still say with certainty where the current message's body starts and ends despite the deviation, it is an anomaly. If the deviation leaves two readings of the framing that disagree, it is an error.

The same input can fall on either side, depending on whether the message has a body. Content-Length together with chunked Transfer-Encoding is `ErrorKind::ContentLengthWithChunked` on a message that carries a body. On a message that never has one (a response to HEAD, a 1xx, 204, or 304 response, or a 2xx response to CONNECT), the framing is certain whatever the headers say, so the same fields are `AnomalyKind::ConflictingFramingHeaders` and parsing goes on. `tests/prop_framing_errors.rs` checks both sides.

A parser records what the peer transmitted and does not correct or reject it, so a deviation that does not change which framing field applies is an anomaly even on a framing field. Whitespace before the colon of `Content-Length` or `Transfer-Encoding` (`Content-Length : 5`) is one `WhitespaceBeforeColon` anomaly per field, raised while the head is scanned, and the field frames the message as if the whitespace were absent. The field bytes stay as received in `raw` and in the event's fields, which is what a later record stores. What remains an error is a framing the parser cannot determine, such as a Transfer-Encoding in an HTTP/1.0 message that can have a body (`ErrorKind::AmbiguousFramingField`). `tests/prop_anomalies.rs` checks the whitespace case on both framing fields for any split of the input.

## Enforcement in This Repository

Nothing mechanically checks this contract across crates, because there is no shared trait to implement. It is enforced by:

- `cargo xtask check` makes two checks that reach a Wire_Crate. `forbid-unsafe` (`xtask/src/manifest.rs`) requires the `#![forbid(unsafe_code)]` line in the crate's library root, and `instant-now-only-in-clock` (`xtask/src/scan.rs`) rejects `Instant::now` outside `mitm-clock`. It does not check a Wire_Crate's dependencies: the rule that a Wire_Crate depends on `bytes` only (and `proptest` in tests) is held by review of its `Cargo.toml` against `crate-map.md`, and the `Denied_Crate` rule by `dependency-policy.md`.
- The lints of rule 10, denied at the crate root with `#![deny(...)]`, caught by `cargo clippy --workspace --all-targets -- -D warnings` in CI. Nothing checks that a new Wire_Crate declares them, so review does.
- The property tests each Wire_Crate adds for split invariance, interleaving invariance, the never-panics property, and the anomaly-versus-error property, and the fuzz target of rule 14, reviewed against this document when a new Wire_Crate's design.md is written.

## Before and After

### Shape of the parser API

```rust
// Before: a parser that returns bytes to write back, which makes it something a
// caller must sit in the relay path and consult before forwarding data.
impl Parser {
    pub fn feed(&mut self, data: &[u8]) -> io::Result<Vec<u8>>;
}

// After (crates/mitm-http1/src/parser.rs): push only ever appends events. There is
// nothing for a caller to act on before relaying continues.
impl Parser {
    pub fn push(&mut self, direction: Direction, input: &[u8], out: &mut Vec<Event>);
    pub fn end(&mut self, direction: Direction, out: &mut Vec<Event>);
}
```

### Terminal state scoped to one direction

```rust
// Before: one struct-wide flag silences both directions on any error, so a broken
// request also hides every later response, which fails interleaving invariance.
struct Parser {
    terminal: bool,
}

// After (crates/mitm-http1/src/parser.rs): each Side tracks its own phase.
pub struct Parser {
    client: Side,
    server: Side,
    requests: VecDeque<RequestInfo>,
}

struct Side {
    phase: Phase, // Head, Body, Awaiting, Terminal, or Switched
    gate: Option<Gate>,
    deferred: BytesMut,
    // ...
}
```

### A switch keeps an earlier error

```rust
// Before: a switch marks both directions Switched, so a request direction that
// already reported an Error is later reported as Switched, and the Error is hidden.
for side in [&mut self.client, &mut self.server] {
    side.phase = Phase::Switched;
}

// After (crates/mitm-http1/src/parser.rs, `Parser::switch`): the fuzz target found
// this case, and `switch_keeps_a_direction_that_already_failed_terminal` covers it.
for side in [&mut self.client, &mut self.server] {
    if !matches!(side.phase, Phase::Terminal) {
        side.phase = Phase::Switched;
    }
    side.gate = None;
    side.deferred.clear();
}
```

### Anomaly versus error

```rust
// Before: any header line with a bare LF instead of CRLF is treated as a parse
// failure, so a single-LF server (RFC 9112 explicitly tolerates this) can never be
// captured at all.
if !crlf {
    return Err(ParseError::InvalidLineEnding);
}

// After (crates/mitm-http1/src/head.rs, `HeadScanner::line_end`): the framing is
// still certain, so the deviation is reported at the LF and scanning goes on.
if !crlf {
    self.anomaly(AnomalyKind::BareLineFeed, lf_offset, out);
}

// But Content-Length together with a chunked Transfer-Encoding on a message that
// has a body leaves two framings (crates/mitm-http1/src/framing.rs,
// `choose_framing`), so it is an error. The caller pushes `Event::Error(error)`,
// returns `Phase::Terminal`, and emits no head event (`accept_request_head`).
if ends_in_chunked(&te_fields) {
    if let Some(first_cl) = cl_fields.first() {
        let second = first_cl.name_offset.max(first_te.name_offset);
        return Err(ctx.error(ErrorKind::ContentLengthWithChunked, second));
    }
}
```

### Streaming instead of buffering

```rust
// Before: the whole body is accumulated before anything is reported, so a
// multi-gigabyte upload holds that many bytes in the parser.
struct BodyDecoder {
    buffer: Vec<u8>,
}
fn feed(&mut self, data: &[u8]) {
    self.buffer.extend_from_slice(data);
}

// After (crates/mitm-http1/src/body.rs): each call's body bytes become a BodyData
// event at once, so only a chunked-body trailer block in progress is ever held.
out.push(body_data(message, data));

fn body_data(message: MessageRef, data: &[u8]) -> Event {
    Event::BodyData(BodyData {
        message,
        data: Bytes::copy_from_slice(data),
    })
}
```

## What This Prevents

- **A parser that can corrupt the relay.** No method exists for a parsing bug to alter or delay bytes meant for a peer.
- **Cross-direction event drift.** Per-direction terminal state keeps one direction's error from changing what the other direction reports, so interleaving invariance holds.
- **Lost captures over harmless deviations.** The anomaly path keeps a connection captured through bare LF endings, folded headers, and similar tolerances that real peers produce.
- **Silent desynchronization.** The error path stops a direction the moment its framing becomes genuinely ambiguous, instead of guessing and misreading every later message.
- **Unbounded memory from a single message.** Streaming body events keep buffered memory bounded by undelivered input, not by message or body size.
- **Panics from adversarial or malformed input.** The lint block and the never-panics property catch what review alone would miss.

## Related Documents

- [Hexagonal Ports and Adapters](../practices/code-quality/hexagonal-ports-and-adapters.md) - The Port and Adapter boundary that Wire_Crates sit outside of
- [Dependency Policy](../practices/code-quality/dependency-policy.md) - Why a Wire_Crate depends on `bytes` only
- [Testing with In-Memory Port Doubles and Failure Injection](../practices/code-quality/testing-with-port-doubles.md) - Fuzzing, conformance, and property-test conventions a Wire_Crate follows
- [Crate Map and Denied Crates](crate-map.md) - Where `mitm-http1` and the other Wire_Crates sit in the Workspace
- [Glossary](glossary.md) - Passive_Parser, Passive_Event, Wire_Crate, and Byte_Exact_Relay definitions
