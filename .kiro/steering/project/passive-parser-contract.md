---
title: Passive Parser Contract
description: "States the push/end shape, event ownership, per-direction terminal state, and anomaly-versus-error rule that every Wire_Crate parser follows"
category: project
tags:
inclusion: always
applicableTo:
version: 1.0.0
---

## Core Principle

**A Passive_Parser only ever turns bytes it is shown into events, and it can never stop the bytes themselves from reaching their peer.** A parsing bug in a Wire_Crate is then a reporting bug, not a relay bug: the Byte_Exact_Relay never depends on whether a parser understood what it saw. Every Wire_Crate repeats this shape; there is no shared trait crate, because a shared crate would be a second dependency of every parser and a Wire_Crate may depend on `bytes` only.

This document is written against `mitm-http1`, the first parser built to it, and is updated in the same change as any later spec (`ws-sse`, `http2`) that finds the contract wrong or incomplete, together with the matching fix to `mitm-http1`, per the amendment rule of `spec-execution.md`.

## RULES

You MUST follow these rules when writing or changing a Wire_Crate:

1. You MUST give every Wire_Crate parser a `push(direction, input: &[u8], out: &mut Vec<Event>)` method and an `end(direction, out: &mut Vec<Event>)` method, and no other way to feed it bytes.
1. You MUST NOT give a parser type a field that names a socket, a file, a clock, or a channel, and MUST NOT give it an `async` method.
1. You MUST NOT give a parser method a return type or a side channel that carries bytes meant for a peer. The only output is the `Event` list appended to `out`.
1. You MUST make every event own its data as `bytes::Bytes`, sliced from a buffer the parser froze itself, so an event outlives the input slice that produced it.
1. You MUST hold terminal state per direction, not per parser. One direction's error MUST NOT silence the other direction's events, because Requirement 1 criterion 10 requires the same per-direction events whatever the interleaving of the two directions' input.
1. You MUST emit exactly one `Anomaly` event, carrying the byte offset of the first deviating byte, for an input that deviates from the protocol but still leaves the current message's framing certain, and MUST continue parsing afterward.
1. You MUST emit exactly one error event, carrying the byte offset of the first offending byte, only when the input leaves the framing of the current message undeterminable, and MUST then enter that direction's terminal state and ignore further input for it.
1. You MUST preserve header or line bytes exactly as received on an `Anomaly`, including the deviating bytes themselves, rather than normalizing them before they reach the event.
1. You MUST buffer only what is needed to complete the current line, header block, or frame header, and MUST emit body or payload bytes as they arrive instead of accumulating a whole body or message.
1. You MUST declare `#![forbid(unsafe_code)]` and deny `unwrap`, `expect`, `panic!`, indexing, `unreachable!`, `todo!`, and `unimplemented!` outside test code, so that no input can panic the parser.
1. You MUST expose a `buffered_bytes()` method (or equivalent) so a property test can assert the bound of rule 9 directly instead of inferring it from timing.
1. You MUST NOT make the Interceptor, or any caller, branch on a parser's terminal state before it continues relaying. A parser's `Result`-free API is what makes this automatic: there is no error for a caller to propagate before forwarding bytes.
1. You MUST test split invariance and interleaving invariance as `proptest` properties: the canonicalized event sequence (merging consecutive body-data events of one message) must not depend on how input is sliced into `push` calls or on the relative order of the two directions' calls.

## Why Anomaly and Error Are Different Events

The two matter because they lead to opposite outcomes for the rest of the connection. An `Anomaly` is swallowed by the capture layer as a note and parsing continues; an error event ends capture of that direction for good. Getting the line wrong in either direction breaks something real:

- Treating a determinable deviation as an error throws away a whole connection's capture over something as harmless as a bare LF line ending, which real servers send.
- Treating an undeterminable deviation (conflicting Content-Length values, or Content-Length together with chunked Transfer-Encoding) as a mere anomaly means the parser has to guess the body length. A wrong guess desynchronizes every later message on the connection, producing garbage events instead of merely incomplete ones.

The rule that decides which is which: if the parser can still say with certainty where the current message's body starts and ends despite the deviation, it is an anomaly. If the deviation leaves two readings of the framing that disagree, it is an error.

## Enforcement in This Repository

Nothing mechanically checks this contract across crates, because there is no shared trait to implement. It is enforced by:

- `cargo xtask check`'s `forbid-unsafe` and `domain-source-scan`-style rules, which already check a Wire_Crate's `#![forbid(unsafe_code)]` line and its dependency graph (`crate-map.md`).
- The `clippy::unwrap_used`, `clippy::expect_used`, `clippy::panic`, and `clippy::indexing_slicing` lints, denied at the crate root, caught by `cargo clippy --workspace --all-targets -- -D warnings` in CI.
- The property tests each Wire_Crate adds for split invariance, interleaving invariance, the never-panics property, and the anomaly-versus-error property, reviewed against this document when a new Wire_Crate's design.md is written.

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

// After (crates/mitm-http1/src/parser.rs): each Side tracks its own state.
struct Parser {
    client_to_server: Side,
    server_to_client: Side,
}

struct Side {
    phase: Phase, // includes Phase::Terminal
}
```

### Anomaly versus error

```rust
// Before: any header line with a bare LF instead of CRLF is treated as a parse
// failure, so a single-LF server (RFC 9112 explicitly tolerates this) can never be
// captured at all.
if !line.ends_with(b"\r\n") {
    return Err(ParseError::InvalidLineEnding);
}

// After (crates/mitm-http1/src/head.rs): the framing is still certain, so the
// deviation is reported and parsing goes on.
if line.ends_with(b"\n") && !line.ends_with(b"\r\n") {
    out.push(Event::Anomaly(Anomaly {
        kind: AnomalyKind::BareLineFeed,
        offset,
        ..
    }));
}
// But a body-bearing message with Content-Length *and* chunked Transfer-Encoding
// has no certain framing, so it is an Error, not an Anomaly:
if has_content_length && is_chunked {
    out.push(Event::Error(ParseError {
        kind: ErrorKind::ContentLengthWithChunked,
        offset,
        ..
    }));
    self.phase = Phase::Terminal;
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

// After (crates/mitm-http1/src/body.rs): each push's body bytes become one
// BodyData event immediately, so buffered_bytes() never grows with body size.
fn feed(&mut self, data: &[u8], out: &mut Vec<Event>) {
    out.push(Event::BodyData(BodyData { message, data: Bytes::copy_from_slice(data) }));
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
