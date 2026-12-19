# Design Document: MITM Logger Wire HTTP/1

## Overview

The wire-http1 spec delivers two things:

1. The Passive_Parser contract: the conventions that every Wire_Crate follows so that a parsing bug can never alter or break the traffic being relayed (Requirement 1).
2. The first parser built to it: `mitm-http1`, a synchronous, allocation-light state machine that turns a copy of the bytes of both directions of one HTTP/1.0 or HTTP/1.1 connection into typed Passive_Events (Requirement 2).

The parser is a pure library. It has no I/O, no clock, no thread, and no output channel toward a peer. The only dependency is `bytes`, and `proptest` in test code. The relay spec uses it to read the first request head of a connection. The http-capture spec attaches it to the relay's tap and builds HTTP_Records from its events.

### Key decisions

| Decision | Choice | Reason |
|---|---|---|
| Where the contract lives | Conventions that each Wire_Crate repeats, written in the steering document `passive-parser-contract.md`. There is no shared trait crate. | A Wire_Crate may depend on `bytes` only (Requirement 1 criterion 3 of the foundation spec), and a shared crate would be a second dependency of every parser. `mitm-capture` is generic over each concrete parser. |
| Input API | `push(direction, &[u8], &mut Vec<Event>)` and `end(direction, &mut Vec<Event>)` | No callbacks, no lifetimes in events, no hidden allocation per call. The caller drains the vector. |
| Event data type | Owned `bytes::Bytes` | Header blocks are frozen once and every field is a zero-copy slice of that block. Events outlive the input slice. |
| Two directions in one parser | One `Parser` value holds both directions and the pairing queue | A response's body framing depends on its request (Requirement 1 criterion 10). |
| Heads | A byte-driven scanner that finishes a head only at the blank line, and checks the bytes of each line as they arrive | Garbage such as a TLS handshake sent to a plaintext port fails at its first bad byte, and no size limit is needed to bound the work. |
| Bodies | Streamed: `BodyData` events carry the bytes of each `push` call that belong to the body | Requirement 1 criterion 6. No body is buffered. |
| Cross-direction dependence | Deferral: a direction waits, holding unparsed input, until the other direction supplies the fact it needs | Makes the per-direction events independent of how the two directions interleave (Requirement 1 criterion 10). |
| Terminal state | Per direction | See Interpretations below. |
| Tolerance | Anomaly events for deviations that leave the framing certain. Terminal error only when the framing cannot be determined. | Settled by the user (Requirement 1 criterion 11). |
| Panics | None possible by construction: the crate denies indexing, `unwrap`, `expect`, and `panic!`, and every `Bytes` slice goes through a checked helper | Requirement 1 criterion 8. `Bytes::slice` panics on a bad range, so no code calls it directly. |
| Fuzzing | `cargo-fuzz` target `http1` in `fuzz/`, outside the Workspace | Requirement 3 criterion 2, and the layout that `testing-with-port-doubles.md` fixes. |

### Interpretations of the requirements

The requirements leave these points open. The design settles each one, and a change of mind starts in requirements.md under the spec-execution steering.

- **Event identity under splitting (Requirement 1 criterion 1).** The parser emits body bytes as they arrive (criterion 6), so the boundaries between `BodyData` events depend on the boundaries of the `push` calls. The design therefore defines "the same Passive_Events" as equal after merging each run of consecutive `BodyData` events of one message into one event. Every other event, including every offset, is identical without any merging. The merge is the function `canonical` of the tests.
- **Terminal state is per direction (Requirement 1 criteria 4 and 10).** If one error made both directions terminal, the events of the other direction would depend on whether its bytes were pushed before or after the error, and criterion 10 would fail. A terminal direction ignores further input. The other direction keeps parsing, and treats the terminal direction as closed when it needs a fact from it.
- **A protocol switch ends HTTP/1.x parsing in both directions (Requirement 2 criteria 7 and 8).** `Upgrade` and `Tunnel` move both directions to `Switched`, drop every held byte, and clear every gate. A direction that already reported an `Error` stays `Terminal`, so a later switch does not hide that error. A switch response whose own framing is an error emits that `Error` and ends only its own direction. The request direction holds the bytes after a CONNECT or Upgrade request until the final response is known, because they are HTTP only if the response does not switch.
- **The end of a direction waits at a gate (Requirement 2 criterion 12 with criterion 1.10).** `end` is final input, but a direction that waits for the other one cannot report `IncompleteHead` or `IncompleteBody` yet, because the held bytes may hold whole messages. It finishes when the gate is released, so the events of a direction do not depend on when `end` is called relative to the other direction's calls.
- **Requirement 2 criterion 9 applies where the headers decide the framing.** A request, or a response that can have a body, with both Content-Length and a chunked Transfer-Encoding, or with conflicting Content-Length values, ends that direction with an error event. For a response that never has a body (to HEAD, 1xx, 204, 304, or a 2xx to CONNECT) the same headers cannot change the framing, so they produce an anomaly under Requirement 1 criterion 11.
- **Framing headers are never guessed, and what was sent is recorded as received.** A Transfer-Encoding in an HTTP/1.0 message ends the direction with an error when the message can have a body, because the length cannot be known and a wrong guess misaligns every later message. On a message that never has a body it is ignored, since the framing is `None` whatever it says. Whitespace before the colon of `Content-Length` or `Transfer-Encoding` is not a framing problem: the parser takes the field as that framing field (the name compared after trimming, as lenient servers do), reports one `WhitespaceBeforeColon` anomaly per field like it does for any other field name, and keeps the field bytes as received in `raw` and in `fields`. The parser does not correct or reject what the peer sent. The original header bytes are what a later YAML record stores (Requirement 2 criterion 13). An unmatched 101 (a 101 with no request) stays an ordinary response with `ResponseWithoutRequest`. It is not switched and not logged specially, and the relay already passes its bytes through unchanged.
- **Event offsets are stream offsets.** Every offset counts the bytes pushed in one direction, from 0, including bytes that were deferred.

### Assumptions

- The parser sees a connection from its first byte. Attaching in the middle of a connection is not supported.
- A caller that wants the parser to use no memory beyond a bounded budget stops calling `push`. The parser itself has no limit (Requirement 1 criterion 6), and the memory it retains is bounded by what it was given, as Property 12 states.
- Content-Encoding, header redaction, and Record building belong to the http-capture spec. This crate reports bodies exactly as the wire carries them, with chunk framing removed.
- `proptest` is the only test-only dependency. The fuzz crate, which is not a Workspace member, additionally depends on `libfuzzer-sys` as test tooling under Requirement 2 criterion 3 of the foundation spec.

## Architecture

```mermaid
flowchart TD
    subgraph Wire_Crates
        H1[mitm-http1<br/>HTTP/1.x Passive_Parser]
        H2[mitm-http2]
        WS[mitm-ws]
        SSE[mitm-sse]
    end
    BYTES[bytes]
    CAP[mitm-capture<br/>Capture_Engine]
    INT[mitm-intercept<br/>Interceptor, relay spec]
    FUZZ[fuzz/<br/>cargo-fuzz, not a Workspace member]
    TESTS[crates/mitm-http1/tests<br/>proptest, conformance]

    H1 --> BYTES
    H2 --> BYTES
    WS --> BYTES
    SSE --> BYTES
    CAP --> H1
    INT -.->|relay spec decides| H1
    FUZZ --> H1
    TESTS --> H1
```

### Dependency rules

- `mitm-http1` depends on `bytes` and nothing else. It declares `#![forbid(unsafe_code)]` and the lint block below. Its test code depends on `proptest`.
- No crate other than `mitm-capture`, and possibly `mitm-intercept` for the first request head, depends on `mitm-http1`. The crate map allows any crate to depend on a Wire_Crate, and the relay spec chooses.
- The crate has no `tokio` dependency. It never names `std::fs`, `std::net`, `std::time`, or `std::thread`. `cargo xtask check` does not enforce this for a Wire_Crate: its source scan (`domain-source-scan`) covers only the Domain_Core crates, it checks Wire_Crates only for `#![forbid(unsafe_code)]` (`forbid-unsafe`) and `Instant::now` (`instant-now-only-in-clock`), and it has no rule that limits a Wire_Crate to `bytes`. Review, `cargo tree`, and `dependency-policy.md` enforce those two rules here.
- The Passive_Parser contract is enforced by steering and by the tests of this spec, not by a trait, as the Key decisions table explains.

### Lint block

```rust
#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented
)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing))]
```

All arithmetic on offsets and counters uses `saturating_add` or `checked_*`. A checked operation that fails ends the direction with `ErrorKind::Internal` instead of panicking. `Internal` is not reachable by any input, and a test with a deliberately corrupted state covers the path.

### Crate layout

```text
crates/mitm-http1/
  Cargo.toml                 bytes (dependency), proptest (dev-dependency)
  src/
    lib.rs                   lint block, module declarations, public re-exports
    event.rs                 Event and every event payload type, DirectionState
    parser.rs                Parser, per-direction state, gates, pairing queue
    head.rs                  HeadScanner: request line, status line, header block, trailer block
    body.rs                  BodyDecoder: length, chunked, until-close
    framing.rs               choose_framing: the framing from the head fields and the paired request
    print.rs                 print_head, print_chunk, print_trailer (see Pretty printing)
    token.rs                 byte classes of RFC 9110 and RFC 9112
    slice.rs                 checked slicing helpers for slices, Bytes, and BytesMut
  tests/
    support/mod.rs           model, wire writer, generators, canonical, runner (with unit tests)
    support_unit.rs          runs the unit tests of support/mod.rs on their own
    prop_split_invariance.rs
    prop_interleaving.rs
    prop_never_panics.rs     Property 8 and Property 9
    prop_roundtrip.rs
    prop_fields.rs
    prop_framing.rs          Property 6 and Property 7
    prop_pairing.rs
    prop_framing_errors.rs
    prop_anomalies.rs
    prop_truncation.rs
    prop_memory.rs
    conformance.rs
    examples.rs
    regressions.rs
    vectors/                 hand-written wire bytes of the RFC 9112 examples (*.http, *.raw) and README.md
    regressions/             input files, one per past fuzz finding or hand-written seed (*.bin)
fuzz/                        outside the Workspace
  Cargo.toml                 its own [workspace], depends on mitm-http1 by path and on libfuzzer-sys
  fuzz_targets/http1.rs
  corpus/http1/              committed seed inputs (c2s-*, s2c-*, conv-*, reg-*); libFuzzer's own
                             40-hex-named inputs are gitignored
```

## Components and Interfaces

### The Passive_Parser contract

Every Wire_Crate parser follows these conventions. The steering document `.kiro/steering/project/passive-parser-contract.md` states them as rules, and `mitm-http2`, `mitm-ws`, and `mitm-sse` repeat them. The shape is shown as a trait for clarity. No crate declares it.

```rust
/// The shape of every Passive_Parser. A parser that consumes one direction only
/// has a `direction` argument that accepts the single variant its protocol uses.
pub trait PassiveParser {
    type Event;

    /// Feed bytes of one direction. Append zero or more events to `out`.
    /// Never clears `out`. Never panics. Accepts any slice length, including zero.
    fn push(&mut self, direction: Direction, input: &[u8], out: &mut Vec<Self::Event>);

    /// The peer of `direction` closed it, or the connection ended. Append the events
    /// that the end of input completes or reveals. A second call for the same
    /// direction does nothing.
    fn end(&mut self, direction: Direction, out: &mut Vec<Self::Event>);
}
```

| Rule | Requirement |
|---|---|
| Methods take `&mut self` and plain slices and vectors. The type holds no socket, file, clock, or channel. | 1.2 |
| No method returns or emits bytes meant for a peer. The only outputs are `Event` values, and the events own copies of captured bytes. | 1.3 |
| The first error event in a direction is followed by silence in that direction: later `push` and `end` calls for it append nothing. | 1.4, 1.5 |
| An event that reports a deviation or an error carries the stream offset of the first byte involved. | 1.4, 1.11 |
| Header names and values are `Bytes` in received order, with their case and repeats unchanged. | 1.7 |
| `Event` implements `Debug`, `Clone`, `PartialEq`, and `Eq`, and every event reports its `Direction`. | 1.1, 1.10 |
| A crate declares `#![forbid(unsafe_code)]` and the lint block above. | 1.8 |
| A crate exposes `buffered_bytes()` for tests and metrics. | 1.6 |

The Interceptor treats a terminal direction as a parser matter only. It never stops relaying because a parser stopped (Requirement 1 criterion 5), and nothing in this API can make it do so: `push` and `end` return no `Result`, and take no reference to a relay.

### Public types of `mitm-http1`

```rust
use bytes::Bytes;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    ClientToServer,
    ServerToClient,
}

/// Names one message of one direction. `ordinal` counts requests in
/// `ClientToServer` and final responses in `ServerToClient`, from 0.
/// Response ordinal n answers request ordinal n. Interim_Responses and the
/// 101 response use the ordinal of the request they answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MessageRef {
    pub direction: Direction,
    pub ordinal: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Version {
    Http10,
    Http11,
}

/// A header or Trailer field. `name` is every byte before the colon, as received,
/// so whitespace before the colon is kept. `value` is every byte after the colon
/// with leading and trailing optional whitespace removed. A value that was folded
/// (obsolete line folding) has its lines joined with one SP; the line breaks stay
/// in the head's `raw` bytes only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: Bytes,
    pub value: Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestHead {
    pub ordinal: u64,
    /// Stream offset of the first byte of the request line. Leading empty lines
    /// that precede it are not part of the head (see `AnomalyKind::LeadingEmptyLine`).
    pub offset: u64,
    /// Every byte of the head, from the request line through the blank line,
    /// exactly as received. `method`, `target`, and every `Field` slice it.
    pub raw: Bytes,
    pub method: Bytes,
    pub target: Bytes,
    pub version: Version,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseHead {
    pub ordinal: u64,
    /// Stream offset of the first byte of the status line.
    pub offset: u64,
    /// Every byte of the head, exactly as received.
    pub raw: Bytes,
    pub version: Version,
    pub status: u16,
    /// Empty when the status line has none (see `AnomalyKind::MissingReasonPhrase`).
    pub reason: Bytes,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyFraming {
    /// No body: HEAD, 1xx, 204, 304 responses, a 2xx response to CONNECT, and a
    /// request with neither Content-Length nor Transfer-Encoding.
    None,
    ContentLength(u64),
    Chunked,
    /// A response body that ends when the server closes the connection.
    UntilClose,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyStart {
    pub message: MessageRef,
    pub framing: BodyFraming,
}

/// Body bytes with Message_Framing removed. Consecutive events of one message
/// may be merged without changing their meaning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyData {
    pub message: MessageRef,
    pub data: Bytes,
}

/// The message is complete. `trailers` holds every Trailer field of a chunked
/// body, in received order, and is empty otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyEnd {
    pub message: MessageRef,
    pub trailers: Vec<Field>,
}

/// The direction ended before `BodyEnd`. `received` counts body bytes emitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncompleteBody {
    pub message: MessageRef,
    pub received: u64,
}

/// The direction ended inside a head. `offset` is the stream offset of the first
/// byte of the partial head, and `received` counts its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncompleteHead {
    pub direction: Direction,
    pub offset: u64,
    pub received: u64,
}

/// A 101 response to a request that carried Upgrade. HTTP/1.x parsing stops in both
/// directions. `request_offset` is the stream offset just past the request, and
/// `response_offset` just past the 101 head, so that the next parser starts there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upgrade {
    pub ordinal: u64,
    /// The protocols of the response's Upgrade header, comma separated and trimmed,
    /// or those of the request's Upgrade header when the response names none.
    pub protocols: Vec<Bytes>,
    pub request_offset: u64,
    pub response_offset: u64,
}

/// A 2xx response to CONNECT. Stops HTTP/1.x parsing like `Upgrade`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tunnel {
    pub ordinal: u64,
    pub request_offset: u64,
    pub response_offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anomaly {
    pub direction: Direction,
    /// Ordinal of the message that the deviation belongs to.
    pub ordinal: u64,
    pub offset: u64,
    pub kind: AnomalyKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub direction: Direction,
    pub offset: u64,
    pub kind: ErrorKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    RequestHead(RequestHead),
    ResponseHead(ResponseHead),
    /// An Interim_Response other than 101. It has no body and no BodyEnd.
    Interim(ResponseHead),
    BodyStart(BodyStart),
    BodyData(BodyData),
    BodyEnd(BodyEnd),
    IncompleteBody(IncompleteBody),
    IncompleteHead(IncompleteHead),
    Upgrade(Upgrade),
    Tunnel(Tunnel),
    Anomaly(Anomaly),
    Error(ParseError),
}

impl Event {
    /// The stream the event was parsed from. `Upgrade` and `Tunnel` report `ServerToClient`.
    pub fn direction(&self) -> Direction;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectionState {
    /// Parsing, or waiting for the other direction.
    Active,
    /// `end` was called and its handling is finished: everything pushed has been
    /// processed and the events that the end reveals were emitted. A direction that
    /// still waits at a gate stays `Active` until the gate is released.
    Ended,
    /// An error event was emitted. Further input is ignored.
    Terminal,
    /// An `Upgrade` or `Tunnel` event was emitted. Further input is ignored.
    Switched,
}

#[derive(Debug)]
pub struct Parser { /* private */ }

impl Default for Parser { /* Parser::new() */ }

impl Parser {
    pub fn new() -> Self;
    pub fn push(&mut self, direction: Direction, input: &[u8], out: &mut Vec<Event>);
    pub fn end(&mut self, direction: Direction, out: &mut Vec<Event>);
    pub fn state(&self, direction: Direction) -> DirectionState;
    /// Bytes held in head buffers, chunked-body trailer buffers, and deferred input.
    /// Never exceeds the bytes pushed.
    pub fn buffered_bytes(&self) -> usize;
}
```

The crate root declares `pub mod event`, `pub mod parser`, and `pub mod print`, and re-exports every type above, `Parser`, `HeadView`, `print_head`, `print_chunk`, and `print_trailer`. `body`, `framing`, `head`, `slice`, and `token` are private modules.

The sequence of events of one message is fixed:

- A request is `RequestHead`, `BodyStart`, zero or more `BodyData`, then `BodyEnd`.
- A final response is the same with `ResponseHead`. Any number of `Interim` events precede its `ResponseHead`.
- A 101 or CONNECT 2xx response is `ResponseHead` followed by `Upgrade` or `Tunnel`, with no `BodyStart`. The `Anomaly` events of the switch (`UnsolicitedUpgrade`, then the framing anomalies) come between them.
- `Anomaly` events for a head precede its head event, because the scanner finds them before the blank line. This includes `WhitespaceBeforeColon` for a Content-Length or Transfer-Encoding field, which therefore also precedes the anomalies that `choose_framing` raises after the head. Anomalies about framing follow the head event, because they come from the decision that follows the head. For a response that waits at a gate, `ResponseWithoutRequest` and the framing anomalies follow `ResponseHead` and precede `BodyStart`. Anomalies in a Trailer block, and bare-LF anomalies of chunk lines, precede `BodyEnd`.
- A request whose framing is an error emits one `Error` and no `RequestHead`, because the framing decision comes before the head event. A final response emits `ResponseHead` before its framing is decided, since the decision may have to wait for the request, so a framing `Error` of a response follows its `ResponseHead`.
- `Interim` is followed by the framing anomalies of its fields, if any, and by no other event.
- `IncompleteBody` or `IncompleteHead` replaces the events that the missing bytes would have produced. An `Error` ends the direction and nothing follows it from that direction.

`MessageRef.direction` repeats the direction for consumers that key a map by message. The `ordinal` is not an Exchange_Number. The Capture_Engine assigns Exchange_Numbers, and maps ordinals to them.

### Anomaly and error kinds

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnomalyKind {
    BareLineFeed,
    ObsoleteLineFolding,
    WhitespaceBeforeColon,
    InvalidFieldValueOctet,
    MissingReasonPhrase,
    LeadingEmptyLine,
    RepeatedContentLength,
    ContentLengthIgnored,
    ConflictingFramingHeaders,
    UnsolicitedUpgrade,
    ResponseWithoutRequest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    InvalidRequestLine,
    InvalidStatusLine,
    InvalidVersion,
    InvalidLineEnding,
    InvalidFieldLine,
    AmbiguousFramingField,
    InvalidContentLength,
    ConflictingContentLength,
    ContentLengthWithChunked,
    UnsupportedTransferEncoding,
    InvalidChunkSize,
    ChunkSizeOverflow,
    InvalidChunkFraming,
    Internal,
}
```

| Anomaly | Trigger | Offset of | Requirement |
|---|---|---|---|
| `BareLineFeed` | A line ends in LF with no CR before it, in a head, a Trailer block, or a chunk line | The LF | 2.13 |
| `ObsoleteLineFolding` | A header line starts with SP or HTAB and continues the previous field | The first byte of the continuation line | 2.11, 2.13 |
| `WhitespaceBeforeColon` | SP or HTAB between a field name and its colon, on any field, Content-Length and Transfer-Encoding included. The scanner raises it, once per field, while it scans the head, so it precedes the head event and every anomaly of `choose_framing`. A framing field with this whitespace still frames the message, on a message with a body and on one without | The first whitespace byte | 2.13 |
| `InvalidFieldValueOctet` | A value byte outside VCHAR, obs-text, SP, and HTAB, including a CR not followed by LF. One anomaly per field value | The first such byte | 2.13 |
| `MissingReasonPhrase` | A status line with the status code and no SP and reason after it | The byte after the status code | 2.13 |
| `LeadingEmptyLine` | An empty line before a request line, which RFC 9112 section 2.2 says a server should ignore. One anomaly per line, and a `BareLineFeed` at its LF when it ends without a CR. The line is not part of `raw` | The line's first byte (its CR, or its LF when it has no CR) | 1.11 |
| `RepeatedContentLength` | Several Content-Length values, all equal. One anomaly per message | The first byte of the first repeated value | 1.11 |
| `ContentLengthIgnored` | A Transfer-Encoding without chunked as its final coding makes the framing until-close, and a Content-Length is present | The first byte of the first Content-Length field name | 1.11 |
| `ConflictingFramingHeaders` | Content-Length values that differ, or Content-Length with a chunked Transfer-Encoding, on a message that never has a body. One anomaly per message | For Content-Length with chunked, the later of the two field names. For differing values, the first byte of the name of the first differing Content-Length field (the earlier offset, when both conflicts occur) | 2.9, 1.11 |
| `UnsolicitedUpgrade` | A 101 response whose request carried no Upgrade header. The parser still switches, because the bytes after a 101 are no longer HTTP | The response's status line | 2.7 |
| `ResponseWithoutRequest` | A response ordinal with no request, after the request direction closed. The body is framed as for an unknown method | The response's status line | 2.5 |

| Error | Trigger | Offset of |
|---|---|---|
| `InvalidRequestLine` | Not exactly method SP target SP version, a method that is not a token, an empty target, or a byte outside the allowed set | The first offending byte |
| `InvalidStatusLine` | Not version SP three digits, optionally SP and a reason, or a CTL byte in the line | The first offending byte |
| `InvalidVersion` | A version token other than `HTTP/1.0` and `HTTP/1.1` | The version's first byte |
| `InvalidLineEnding` | A CR that is not followed by LF in a start line, a field name, a Trailer line outside a value, or a chunk-size line. A CR inside a field value is an `InvalidFieldValueOctet` anomaly instead | The CR |
| `InvalidFieldLine` | In a head: a field line with no colon, an empty or non-token name, or a continuation line with no field before it. In a Trailer block the same conditions are `InvalidChunkFraming` | The first offending byte. For a line with no colon, the first byte of its line ending |
| `AmbiguousFramingField` | On a message that can have a body: a Transfer-Encoding in an HTTP/1.0 message, with or without whitespace before its colon | The field name's first byte of the first such field |
| `InvalidContentLength` | A Content-Length value that is empty, has a non-digit, or exceeds `u64::MAX` | The value's first byte |
| `ConflictingContentLength` | Content-Length values that differ, on a body-bearing message | The first byte of the first differing value |
| `ContentLengthWithChunked` | A body-bearing message with Content-Length and a chunked Transfer-Encoding | The first byte of the later of the two field names |
| `UnsupportedTransferEncoding` | A request whose Transfer-Encoding does not end in chunked | The first byte of the value of the last Transfer-Encoding field |
| `InvalidChunkSize` | A chunk-size line with no hex digit first, or a byte that is not hex, SP, HTAB, `;`, or a line ending | The offending byte |
| `ChunkSizeOverflow` | A chunk size above `u64::MAX` | The digit that overflows |
| `InvalidChunkFraming` | Chunk data not followed by CRLF or LF, or an invalid Trailer line | The offending byte |
| `Internal` | A checked operation failed. No input reaches this | The current offset |

### Processing model

`Parser` holds one `Side` per direction and one `VecDeque<RequestInfo>` for pairing.

```rust
struct Side {
    /// Stream offset of the next byte to process. Bytes in `deferred` follow it.
    offset: u64,
    phase: Phase,
    /// Ordinal of the next message of this direction.
    ordinal: u64,
    /// Unprocessed input kept while `gate` is set, starting at offset `offset`.
    deferred: BytesMut,
    gate: Option<Gate>,
    /// `end` was called. Later input is ignored.
    ended: bool,
    /// The end of input has been handled: nothing more is emitted for this side.
    finished: bool,
}

enum Phase {
    /// Scanning the next head.
    Head(HeadScanner),
    /// Decoding the body of one message.
    Body { message: MessageRef, decoder: BodyDecoder },
    /// Waiting at a gate. The side's `gate` holds what the head needs.
    Awaiting,
    Terminal,
    Switched,
}

/// A response head whose framing waits for its request.
struct PendingResponse {
    message: MessageRef,
    /// Stream offset of the first byte of the status line.
    offset: u64,
    version: Version,
    status: u16,
    fields: Vec<ScannedField>,
}

/// What a direction waits for before it may process more input.
enum Gate {
    /// ServerToClient: the head of response `n` is out, and its framing needs request `n`.
    RequestHead(Box<PendingResponse>),
    /// ServerToClient: the head of a 101 or CONNECT 2xx response is out, and the
    /// switch event needs request `n` complete.
    RequestEnd(Box<PendingResponse>),
    /// ClientToServer: request `n` carried CONNECT or Upgrade and is complete, and
    /// what follows it is HTTP only if the final response to it does not switch.
    Outcome(u64),
}

struct RequestInfo {
    ordinal: u64,
    method: MethodClass,
    /// The protocols of every Upgrade header of the request, comma separated and trimmed.
    upgrade: Vec<Bytes>,
    /// Stream offset just past the request, once the request message is complete.
    end_offset: Option<u64>,
}

enum MethodClass {
    Head,
    Connect,
    Other,
}
```

`push` returns at once when the direction has `ended`, or is `Terminal` or `Switched`. Otherwise it appends the input to `deferred` when the direction has a gate (an offset that would overflow ends the direction with `ErrorKind::Internal`), or processes it. After every `push` and `end`, `settle` runs until nothing changes. For each direction, client first:

1. When the direction has a gate and the gate is met, `release` clears the gate, finishes the response head it held (for `RequestHead` and `RequestEnd`), and processes the deferred bytes. That may set a new gate.
2. Otherwise, when the direction has `ended`, is not `finished`, and has no gate, `finish_end` handles the end of its input (see "The end of a direction").

A gate is met when its condition holds, or when the direction it waits for is closed. The conditions are: for `RequestHead(p)`, request `p.ordinal` is in the pairing queue. For `RequestEnd(p)`, that request has its `end_offset` (or is no longer in the queue). For `Outcome(n)`, the server's ordinal is above `n`. A direction is closed when it is `finished`, `Terminal`, or `Switched`.

Processing a byte slice runs a loop over `Phase`. When the direction has a gate, the rest of the slice goes to `deferred` and the loop stops.

- `Head`: the `HeadScanner` consumes bytes until the blank line, emitting anomalies as it finds them. At the blank line it hands back the scanned head, and the parser decides what follows (below). A scanner error has already appended its `Error`, and the direction is `Terminal`.
- `Body`: `BodyDecoder::feed` consumes bytes and emits `BodyData` for the body bytes, and `BodyEnd` when the body completes. For a length of `n`, the decoder copies at most the remaining `n` bytes of the slice. Bytes after the end start the next head in the same loop. A request that completes records its `end_offset`, and one that carries CONNECT or an Upgrade header and has no final response yet sets `Gate::Outcome` on `ClientToServer`.
- `Awaiting`: never reached while the side has a gate, because the gate check comes first.
- `Terminal` and `Switched`: the slice is dropped.

```mermaid
stateDiagram-v2
    [*] --> Head
    Head --> Body: head complete, framing known
    Head --> Awaiting: response head, request not yet known or not yet complete
    Awaiting --> Body: gate met, ordinary response
    Awaiting --> Switched: gate met, 101 or CONNECT 2xx
    Body --> Head: BodyEnd
    Head --> Switched: 101 or CONNECT 2xx, request complete
    Head --> Terminal: error event
    Body --> Terminal: error event
    Awaiting --> Terminal: framing error after the gate
    Head --> Ended: end, no gate
    Body --> Ended: end, no gate
```

The `Outcome` gate is not a phase of its own: the client direction stays in `Head`, holds every later byte in `deferred`, and leaves the gate when the response direction has produced the final response to that request, or has closed. A switch drops the held bytes.

#### The end of a direction

`end` marks the direction `ended`. A direction that still has a gate cannot be finished, because the bytes it holds may contain more messages. `settle` finishes it after the gate is released, and then `finish_end` runs: a `Head` phase that holds any byte (a pending CR included) emits `IncompleteHead` with the offset of its first byte and the bytes it received. A `Body` phase calls `BodyDecoder::end`, which emits `BodyEnd` for an until-close body, `IncompleteBody` for a length or chunked body, and nothing for a body of framing `None`. The direction then reports `DirectionState::Ended`, and counts as closed for the other direction's gates. Input pushed after `end` is ignored. A second `end` does nothing. A terminal or switched direction stays silent.

#### Deciding what follows a head

For a request head, in order:

1. Choose the framing under "Body framing". A framing error emits one `Error` and ends the direction. No `RequestHead` is emitted.
2. Advance the ordinal and record `RequestInfo { method, upgrade, end_offset: None }`. The method is `Head`, `Connect`, or `Other`, compared case-sensitively as RFC 9110 requires.
3. Emit `RequestHead`, the framing anomalies, and `BodyStart`. A request with framing `None` completes at once: the decoder emits `BodyEnd` and the request gets its `end_offset`.
4. When the request completes and its method is CONNECT, or it carries an Upgrade header, set `Gate::Outcome(n)` on `ClientToServer`. Everything pushed after the request goes to `deferred`.

For a response head:

1. A status of 100 to 199 other than 101 emits `Interim` with the pending ordinal, then any framing anomalies of its fields, and does not advance the ordinal. It needs no request information, so it never waits.
2. A final response emits `ResponseHead`. When request `n` is in the pairing queue, or the request direction is closed, the parser goes on to step 3. Otherwise it sets `Gate::RequestHead` and the direction becomes `Awaiting`.
3. When request `n` exists and the response switches (status 101, or a 2xx status to CONNECT), the parser needs the request complete. With its `end_offset` known it switches (step 4). When the request direction is closed with the request incomplete, it switches with the request direction's current offset as `request_offset`. Otherwise it sets `Gate::RequestEnd` and the direction becomes `Awaiting`.
4. A switch removes the request from the queue and emits `Anomaly(UnsolicitedUpgrade)` first when a 101 answers a request with no Upgrade header. It then runs "Body framing" on the response and emits its anomalies (for example `ConflictingFramingHeaders`). The framing is certain (`None`) for both, so this step never produces an `Error`. It then emits `Upgrade` or `Tunnel`, with the protocols of the response's Upgrade header, or those of the request when the response names none. Both directions become `Switched`, except a direction that already reported an `Error`, which stays `Terminal`. Every deferred byte is dropped, every gate is cleared, and the pairing queue is emptied.
5. Any other final response takes its request out of the queue. With no request (the request direction closed first), it emits `Anomaly(ResponseWithoutRequest)` and frames the body as for an unknown method. This includes a 101 or a CONNECT 2xx with no request, because there is no request offset to report: it is an ordinary response, and a 101 has framing `None`. The parser then chooses the framing under "Body framing". A framing error emits one `Error` after the `ResponseHead` and ends the direction without advancing the ordinal. Otherwise it advances the ordinal and emits the framing anomalies and `BodyStart`. A non-2xx response to CONNECT, and a response other than 101 to an Upgrade request, are ordinary responses.

Both gates exist because the byte-exact connection gives no order between the two directions. The gate mechanism, not an assumption about ordering, keeps the events of each direction independent of how the two directions interleave.

#### Body framing (Requirement 2 criterion 3)

`choose_framing(&FramingInput) -> Result<FramingOutcome, ParseError>` takes the message reference, the version, the status (`None` for a request), the method class of the paired request, and the header fields with the stream offset of each field's name and value. It returns the `BodyFraming` and the anomalies it found, or the error that leaves the framing undeterminable. It follows RFC 9112 section 6.3 in this order:

1. A message that never has a body (a response to HEAD, a 1xx including 101, a 204, a 304, or a 2xx to CONNECT) has framing `None`, and this step never fails. It reports `ConflictingFramingHeaders` when Content-Length values differ or a Content-Length comes with a chunked Transfer-Encoding, and `RepeatedContentLength` for equal repeats. It ignores unparseable Content-Length values, and Transfer-Encoding on an HTTP/1.0 message. Field names are compared after trimming trailing SP and HTAB, so `Content-Length : 5` is a Content-Length field. This step raises no `WhitespaceBeforeColon` anomaly: the scanner has already raised one for each such field, ahead of `RepeatedContentLength` and `ConflictingFramingHeaders`.
2. Whitespace before the colon of a Content-Length or Transfer-Encoding field changes nothing here. The field takes part in every rule below (including the conflict checks) exactly as if the whitespace were absent.
3. Transfer-Encoding is present:
   - On an HTTP/1.0 message: `AmbiguousFramingField` (Requirement 2 criterion 13 treats HTTP/1.0 chunking as a framing-relevant deviation, so it is an error, not an anomaly, because guessing the length wrong desyncs the stream).
   - Ending in `chunked` (case-insensitively, exactly the token `chunked` as the last non-empty coding over all Transfer-Encoding fields): a Content-Length at the same time is `ContentLengthWithChunked` (Requirement 2 criterion 9), otherwise `Chunked`.
   - Not ending in `chunked`: for a request, `UnsupportedTransferEncoding` (a client must not send an unparseable body). For a response, `UntilClose`, with `ContentLengthIgnored` when Content-Length is also present.
4. No Transfer-Encoding, Content-Length is present: every Content-Length value (the field may repeat) is parsed in order. A value that is not digits that fit in `u64` is `InvalidContentLength`. Values that differ are `ConflictingContentLength`. Equal repeats give one `RepeatedContentLength` anomaly and keep the value. Otherwise `ContentLength(n)`.
5. Neither header: a request is `None`. A response is `UntilClose`.

A request never gets `UntilClose`: the client's connection close could not be observed in time to free the server's parser, so `None` is used for a request with no length header, matching RFC 9112. An HTTP/1.0 request without Content-Length therefore emits `BodyStart` with framing `None` and `BodyEnd` at once.

### HeadScanner

`HeadScanner` reads one head, tolerant of input split at any byte. It is byte driven: `HeadScanner::new(kind, ordinal, start_offset)` takes the kind of head (`HeadKind::Request`, `HeadKind::Response`, or `HeadKind::Trailer(direction)` for the Trailer block of a chunked body, which has no start line), the ordinal for its anomalies, and the stream offset of the first byte it will see. `feed(input, out)` returns the number of bytes it used and a `ScanStatus`: `NeedMore`, `Done(ScannedHead)`, or `Failed` (the `Error` is already in `out`, and the scanner ignores further input). A `Done` consumes only up to the blank line, and the caller starts the next head at the rest of the slice.

A `ScannedHead` holds the stream offset of the start line, `raw` (every byte from the start line through the blank line, frozen once), the `StartLine` (`Request`, `Response`, or `Trailer`, whose byte strings slice `raw`), and the fields. Each `ScannedField` holds the public `Field`, the stream offsets of its name and its value (for `choose_framing`), and `ws_before_colon`.

The scanner keeps every byte of the head so far in one `BytesMut` and checks each byte as it arrives, with a small state machine for the start line and another for the position inside a field line. A bad byte fails at that byte, so garbage fails at its first offending byte and no size limit is needed. It recognizes a line ending as CRLF or bare LF (`BareLineFeed` anomaly). A CR is held pending until the next byte shows whether it ends the line: if the next byte is LF they form one line ending, otherwise the CR is `InvalidLineEnding`, except inside a field value, where it is an `InvalidFieldValueOctet` anomaly. Empty lines before a request line raise `LeadingEmptyLine` and are not kept in `raw`.

A continuation line (leading SP or HTAB) raises `ObsoleteLineFolding` and is joined to the previous field: the parsed value joins the trimmed lines with one SP, and `raw` keeps the original bytes. Field name bytes are checked against the `token` class of RFC 9110 section 5.6.2. A name followed by SP or HTAB before the colon keeps that whitespace in `Field.name` and sets `ws_before_colon`. The scanner raises one `WhitespaceBeforeColon` anomaly for it at the first whitespace byte, for every field name alike, and `choose_framing` raises none of its own. Value bytes are checked against `field-vchar` extended with obs-text, SP, and HTAB; the first disallowed byte in a field value raises one `InvalidFieldValueOctet` anomaly for that field, and the byte stays in `raw` and in the parsed value. A status line with no SP after the three digits has an empty `reason` and raises `MissingReasonPhrase`. The head ends at an empty line after the start line.

The scanner also exposes `buffered_bytes()` (the length of the head buffer), `position()`, `head_offset()`, and `in_progress()`, which `Parser` uses for `buffered_bytes()` and for `IncompleteHead`.

### BodyDecoder

```rust
enum BodyDecoder {
    None,
    Fixed { remaining: u64, received: u64 },
    UntilClose { received: u64 },
    Chunked(ChunkDecoder),
}

struct ChunkDecoder {
    state: ChunkState,
    /// Stream offset of the next byte.
    pos: u64,
    /// Body bytes emitted so far.
    received: u64,
}

enum ChunkState {
    Size { size: u64, any: bool, cr: Option<u64> },
    Extension { size: u64, cr: Option<u64> },
    Data { remaining: u64 },
    DataCrlf { cr: Option<u64> },
    Trailer(Box<HeadScanner>),
    Failed,
}

enum Feed {
    Continue,
    Done { consumed: usize },
    Failed,
}
```

`BodyDecoder::feed(message, input, out)` returns `Result<Feed, ErrorKind>`; the `Err` is `ErrorKind::Internal` only, and the parser turns it into an `Error` event. The decoder is not `Clone` or `Eq`. `BodyDecoder::chunked(start_offset)` takes the stream offset of the first body byte, so that the anomalies and errors of the chunk grammar carry stream offsets.

`None` completes at its first `feed` with `BodyEnd` and consumes nothing. `Fixed` and `UntilClose` copy input directly into `BodyData` events with no parsing, and `received` counts the bytes emitted. `Chunked` runs the chunk grammar of RFC 9112 section 7.1 one byte at a time, except that chunk data is copied as a slice. It reads the chunk size into a number as digits arrive and holds no line buffer. Extension bytes after the digits are checked (`field-vchar`, SP, HTAB) and ignored, a line ending ends the line (with `BareLineFeed` applying here too), chunk data of that length is emitted as `BodyData`, and a line ending follows the data. A size of zero starts the Trailer block, which a `HeadScanner` in trailer mode parses. It emits the same anomalies as for a head, and an invalid Trailer line is `InvalidChunkFraming`. `BodyEnd` carries its fields. `ChunkSizeOverflow` is raised when the value is already above `u64::MAX >> 4` and one more digit arrives, so the check never computes an overflowing value.

At `end`, `UntilClose` emits `BodyEnd` with no trailers, `Fixed` and `Chunked` emit `IncompleteBody` with the body bytes received so far (chunk framing is not counted), and `None` emits nothing.

### Pretty printing

Requirement 2 and Requirement 1 ask for parsing. This design adds a printer because the testing strategy's round-trip property needs one, and because a capture consumer benefits from being able to render a parsed message back to wire bytes for display and for the conformance tests:

```rust
/// Renders a RequestHead or ResponseHead and its fields back to the bytes RFC 9112
/// would accept, using CRLF line endings, no obsolete folding, and no whitespace
/// before a colon, regardless of the anomalies the original wire bytes carried.
/// A response status renders as three digits, and an empty field value renders as
/// `Name:` with no trailing SP.
pub fn print_head(head: &HeadView<'_>) -> Bytes;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadView<'a> {
    Request(&'a RequestHead),
    Response(&'a ResponseHead),
}

/// Renders one chunk: the size in lowercase hex, CRLF, the data, CRLF. Empty data
/// renders as "0\r\n\r\n", so a caller prints the last chunk with `print_trailer`.
pub fn print_chunk(data: &[u8]) -> Bytes;

/// Renders the last chunk and its Trailer fields: "0\r\n", each field, "\r\n".
pub fn print_trailer(trailers: &[Field]) -> Bytes;
```

`print_head` is not required to reproduce the original bytes: Requirement 1 criterion 9 asks that the structure be reconstructible, not that the bytes be literally regenerated, and the anomalies of Requirement 2 criterion 13 are themselves deviations from canonical form. The round-trip property (Property 4) therefore parses, prints, reparses, and compares the structured result, not the bytes.

## Data Models

### Offsets and ordinals

Every `u64` offset in an event counts bytes of one `Direction`'s stream from 0, including bytes that passed through `deferred`. `MessageRef.ordinal` counts messages of one direction from 0. These are internal to the parser; the Capture_Engine is the layer that assigns Session_Identifier and Exchange_Number and need not reuse these numbers.

### Field value normalization

| Input | `Field.value` |
|---|---|
| `Foo:  bar  ` | `bar` (surrounding OWS stripped, per RFC 9110 field-value) |
| `Foo: bar\r\n baz` (obsolete fold) | `bar baz` (fold replaced by one SP) |
| `Foo:bar` | `bar` (colon with no following space is valid) |
| `Foo: ba\x01r` | `ba\x01r` (kept, with one `InvalidFieldValueOctet` anomaly) |

### Example event sequence

A request with a 3-byte body, pushed in three pieces, produces (with `n` the ordinal and `s` the request's start offset):

```text
push(ClientToServer, b"GET / HTTP/1.1\r\nHost: a\r\nContent-Length: 3\r\n\r\n")
  -> RequestHead{ ordinal: n, offset: s, method: "GET", ... }
  -> BodyStart{ message: (ClientToServer, n), framing: ContentLength(3) }
push(ClientToServer, b"ab")
  -> BodyData{ message: (ClientToServer, n), data: b"ab" }
push(ClientToServer, b"c")
  -> BodyData{ message: (ClientToServer, n), data: b"c" }
  -> BodyEnd{ message: (ClientToServer, n), trailers: [] }
```

Splitting the first `push` anywhere, for example after `"GET"`, changes nothing except that the `RequestHead` event appears only once the blank line arrives; no event is duplicated or reordered.

## Correctness Properties

*A property is a characteristic or behavior that should hold true across all valid executions of a system — essentially, a formal statement about what the system should do. Properties serve as the bridge between human-readable specifications and machine-verifiable correctness guarantees.*

### Acceptance criteria prework

Prework for every acceptance criterion of this spec is recorded with the `prework` tool before the properties below were written. The classifications are summarized here; the full prework is in the tool's stored analysis for this feature.

| Criterion | Classification | Note |
|---|---|---|
| 1.1 | PROPERTY | Split invariance, Property 1 |
| 1.2 | no test | Structural: no I/O call exists to test against. Covered by the source scan and review. |
| 1.3 | no test | Structural: the API has no output channel. Covered by review of the public API. |
| 1.4 | PROPERTY | Terminal-on-error, folded into Property 8 with the offset check |
| 1.5 | no test (this spec) | The Interceptor's behavior is the relay spec's. This spec's contract note and Property 8 cover that nothing in the API can block relaying. |
| 1.6 | PROPERTY | Streaming and no buffering beyond the current unit, Property 12 |
| 1.7 | PROPERTY | Field order and case preserved, Property 5 |
| 1.8 | PROPERTY | Never panics, Property 9 |
| 1.9 | PROPERTY | Round-trip reconstruction, Property 4 |
| 1.10 | PROPERTY | Interleaving invariance, Property 2 |
| 1.11 | PROPERTY | Anomaly-then-continue vs terminal-only-when-undeterminable, Property 10 |
| 2.1 | PROPERTY | Request head fields captured, folded into Property 5 |
| 2.2 | PROPERTY | Response head fields captured, folded into Property 5 |
| 2.3 | PROPERTY | Body length determination, Property 6 |
| 2.4 | PROPERTY | Chunk framing removed and trailers captured, Property 7 |
| 2.5 | PROPERTY | Pipelined pairing in order, Property 3 |
| 2.6 | EXAMPLE | Interim response association: one concrete sequence per status code is clearer than a property here |
| 2.7 | EXAMPLE | Upgrade naming the protocol: a handful of concrete Upgrade values |
| 2.8 | EXAMPLE | CONNECT tunnel event: one concrete sequence |
| 2.9 | PROPERTY | Conflicting length/chunked framing is an error, Property 11 |
| 2.10 | EXAMPLE | HTTP/1.0, connection closes after one response: one concrete exchange in `tests/examples.rs`, and a conformance vector for the until-close response |
| 2.11 | PROPERTY | Bare LF, obsolete folding, any-case header names preserved, folded into Property 5 and Property 10 |
| 2.12 | PROPERTY | Incomplete body at connection end, Property 13 |
| 2.13 | PROPERTY | Anomaly kinds and the header/line kept as received, Property 10 |
| 3.1 | PROPERTY | This is the verification requirement itself; Property 1 and Property 2 are that test |
| 3.2 | no test | CI configuration, not a code property |
| 3.3 | no test | CI configuration, not a code property |

### Reflection on redundant properties

The prework above lists fifteen testable criteria. Several collapse into one property because one test exercises all of them at once:

- 1.4 and 1.5 do not need a property beyond what Property 8 already checks (an error event ends the direction with a correct offset); criterion 1.5 is a relay-spec behavior with no code in this crate to assert against, so it is covered by the contract note and by Property 8's offset check, not by a separate property.
- 1.7, 2.1, 2.2, and 2.11 all assert that captured header data matches what a model parser derived from the same tolerant grammar would produce. One property (Property 5) checks field name case, order, repeats, folding, and bare-LF tolerance together, because they are all facets of "the captured fields equal the model's fields".
- 2.11 and 2.13 both concern anomalies on tolerated deviations. Property 10 covers the full set of `AnomalyKind` triggers in one property parameterized over the deviation kind, rather than one property per kind.
- 3.1 is the specification of the test, not an independent property to add.

Thirteen properties remain, numbered 1 to 13.

### Property 1: Split invariance

*For any* valid two-direction byte stream and *for any* way of splitting each direction's bytes into non-empty slices, feeding the slices to `Parser::push` one at a time (in the original per-direction order, each direction's slices fed as a separate direction) and calling `end` on both, the resulting events equal, after merging consecutive `BodyData` events of the same message, the events produced by feeding each direction's bytes as a single slice.

**Validates: Requirements 1.1, 3.1**

### Property 2: Interleaving invariance

*For any* valid two-direction byte stream and *for any* interleaving of the calls that deliver each direction's bytes to `Parser::push` (any assignment of relative call order between the two directions, with each direction's own bytes kept in order and split arbitrarily), the canonical events of each direction, taken separately, equal the canonical events of that direction when the other direction's bytes are delivered as a single call before any of this direction's calls.

**Validates: Requirements 1.10, 3.1**

### Property 3: Pipelined responses pair with their requests in order

*For any* sequence of N valid requests sent back to back on `ClientToServer` before any response arrives, and N valid final responses sent back to back on `ServerToClient`, the `k`-th `ResponseHead` (or `Upgrade`/`Tunnel` event, by ordinal) that `Parser` emits has the same ordinal as the `k`-th `RequestHead`, for every `k` from 0 to N-1.

**Validates: Requirements 2.5**

### Property 4: Round-trip reconstruction of message structure

*For any* valid request or response head with a field list, and *for any* chunked body with a Trailer list, printing the head with `print_head` (and the chunks with `print_chunk`/`print_trailer`) and parsing the printed bytes again yields a head (and body events) that is equal to the original after discarding `raw` and any offset field, and after replacing the original's anomaly-only deviations (folding, bare LF, missing reason phrase, repeated equal Content-Length, whitespace before any colon) with their canonical form.

**Validates: Requirements 1.9**

### Property 5: Header fields are captured in received order, case, and repetition, independent of folding and line-ending style

*For any* list of header fields, each with an arbitrary name (valid token, arbitrary ASCII case), an arbitrary permitted value, and an independent choice of CRLF or bare LF line ending and of obsolete line folding for its value, assembling them into a head and parsing it yields a `fields` list of the same length, in the same order, where each `Field.name` has exactly the original case and `Field.value` equals the original value with folding collapsed to single spaces and surrounding optional whitespace removed.

**Validates: Requirements 1.7, 2.1, 2.2, 2.11**

### Property 6: Body length is determined per RFC 9112 section 6

*For any* response status code and request method pair and *for any* combination of a present-or-absent Content-Length and a present-or-absent chunked Transfer-Encoding that is not itself a framing conflict, the `BodyFraming` that `Parser` reports equals the value the reference table of RFC 9112 section 6.1 to 6.3 assigns: `None` for a response to HEAD and for 204 and 304 (a `BodyStart` with framing `None`, then `BodyEnd`); for a 1xx other than 101, no `BodyStart` at all, because the parser reports an `Interim` event, which has no body; for a 2xx to CONNECT, no `BodyStart` either, because the parser reports a `Tunnel` event instead of a body (the table's `None`); `Chunked` when chunked Transfer-Encoding with no conflict is present; `ContentLength(n)` when only a well-formed Content-Length is present; and `UntilClose` for any other response with neither header, with a request in the equivalent case instead framed as `None`. The 101 response is left to Property 3 and the example tests.

**Validates: Requirements 2.3**

### Property 7: Chunked bodies are de-framed and Trailer fields are captured

*For any* sequence of chunk sizes and chunk payload bytes and *for any* Trailer field list, assembling them into a chunked message body and parsing it yields `BodyData` events whose concatenated bytes equal the concatenation of the chunk payloads with no chunk-size or CRLF framing bytes present, followed by a `BodyEnd` whose `trailers` equals the original Trailer field list in order.

**Validates: Requirements 2.4**

### Property 8: An error event ends the direction, names the first offending byte, and silences further input

*For any* valid prefix of a direction's byte stream followed by an input that is undeterminable for framing (an invalid start line, an invalid field line, an unparseable or conflicting Content-Length on a body-bearing message, Content-Length together with chunked Transfer-Encoding on a body-bearing message, an unsupported Transfer-Encoding on a request, or invalid chunk framing), `Parser` emits exactly one `Error` event whose `offset` equals the stream offset of the first byte of the invalid input, `Parser::state` for that direction becomes `Terminal`, and any further bytes pushed to that direction, or to `end`, produce no further events for that direction.

**Validates: Requirements 1.4, 1.5**

### Property 9: The parser never panics

*For any* arbitrary byte sequence, of any length, split in any way, pushed to either or both directions in any order, interspersed with `end` calls, `Parser::push` and `Parser::end` return normally (no panic, no abort), including for pushes after `end`, and after every call `buffered_bytes()` returns a value no greater than the total bytes pushed so far.

**Validates: Requirements 1.8**

### Property 10: Tolerated deviations are reported as anomalies that preserve the original bytes, and parsing continues

*For any* valid message into which exactly one tolerated deviation has been injected (a bare LF line ending, obsolete line folding, whitespace before a field's colon (including that of the Content-Length or Transfer-Encoding field that frames a message with a body), an invalid-but-representable octet in a field value, a missing reason phrase, a leading empty line, or a repeated Content-Length with equal values), `Parser` emits exactly one `Anomaly` event with the `AnomalyKind` matching the injected deviation and an `offset` at the first byte of the deviation, the direction's `Parser::state` remains `Active` (not `Terminal`) afterward, and the head or line event that follows carries the field or line exactly as received, including the deviation's bytes. The same holds, for any split of the input, when the deviation is whitespace before the colon of the Content-Length or Transfer-Encoding field that frames a message with a body: the field still frames the body, one anomaly is emitted at the whitespace, and the field is carried as received.

**Validates: Requirements 1.11, 2.11, 2.13**

### Property 11: Conflicting Content-Length and Transfer-Encoding on a body-bearing message is a terminal error

*For any* body-bearing request or response (not a response to HEAD, not 1xx/204/304, not a 2xx to CONNECT) that carries both a chunked Transfer-Encoding and a Content-Length, or two or more differing Content-Length values, `Parser` emits an `Error` with `ErrorKind::ContentLengthWithChunked` or `ErrorKind::ConflictingContentLength` respectively and the direction becomes `Terminal`, while the same combination on a message that can never have a body (a response to HEAD, 1xx, 204, 304, or a 2xx to CONNECT) instead produces an `Anomaly` with `AnomalyKind::ConflictingFramingHeaders` and the direction remains `Active`.

**Validates: Requirements 2.9, 1.11**

### Property 12: Buffered memory is bounded by undelivered input, not by message size

*For any* sequence of `push` calls that together deliver a head of length H followed by N bytes of a body whose complete length is M (H, N, and M unconstrained), at every point before the head's blank line is seen `buffered_bytes()` does not exceed the number of head bytes delivered so far, and once the body has started `buffered_bytes()` does not exceed a constant independent of M and N (the decoder holds no body bytes between calls; the test uses 64 bytes, and once the head is complete the parser holds nothing of it).

**Validates: Requirements 1.6**

### Property 13: Incomplete input at connection end is reported with the bytes received

*For any* valid head followed by a `BodyFraming::ContentLength(m)` or `Chunked` body of which only a strict prefix of `k < m` (or, for Chunked, fewer than all chunks) bytes is delivered before `Parser::end` is called for that direction, `Parser` emits `IncompleteBody` with `received` equal to the number of body bytes that were delivered as `BodyData` before `end`, and no `BodyEnd` event is emitted for that message. An end of input strictly inside a head instead emits `IncompleteHead` with `received` equal to the number of head bytes delivered.

**Validates: Requirements 2.12**

## Error Handling

| Condition | Detection | Result |
|---|---|---|
| Invalid request or status line, field line, version token, or line ending | `HeadScanner` | `Error` with the matching `ErrorKind`, offset of the first bad byte, direction becomes `Terminal` |
| Transfer-Encoding on an HTTP/1.0 message, with or without whitespace before its colon | `choose_framing` | `Error(AmbiguousFramingField)`, direction `Terminal` |
| Content-Length value unparsable, or differing values, on a body-bearing message | `choose_framing` | `Error(InvalidContentLength)` or `Error(ConflictingContentLength)`, direction `Terminal` |
| Content-Length with chunked Transfer-Encoding, on a body-bearing message | `choose_framing` | `Error(ContentLengthWithChunked)`, direction `Terminal` |
| Same two conditions above, on a message that can never have a body | `choose_framing` | `Anomaly(ConflictingFramingHeaders)`, direction stays `Active`, framing is `None` |
| Transfer-Encoding on a request that does not end in `chunked` | `choose_framing` | `Error(UnsupportedTransferEncoding)`, direction `Terminal` |
| Invalid chunk-size line, chunk-size overflow, missing chunk-data line ending, or invalid Trailer line | `BodyDecoder::Chunked` | `Error` with the matching `ErrorKind`, direction `Terminal` |
| Bare LF (in a head, a chunk line, or a Trailer block), obsolete folding, whitespace before any colon (framing fields included), a disallowed-but-representable value octet, a missing reason phrase, a leading empty line, or a repeated equal Content-Length | `HeadScanner` / `BodyDecoder::Chunked` / `choose_framing` | `Anomaly` with the matching `AnomalyKind`, parsing continues, the field or line is kept as received |
| A 101 response to a request with no Upgrade header | response head handling | `Anomaly(UnsolicitedUpgrade)`, then `Upgrade` and `Switched` as usual |
| A final response with no matching `RequestInfo` after the request direction has closed | response head handling | `Anomaly(ResponseWithoutRequest)`, body framed as for an unknown method, parsing continues |
| `end` while the direction waits at a gate | `settle` | Nothing yet. The direction finishes, and emits what its end reveals, when the gate is released, which may be in a later call |
| Connection ends mid-head | `end` | `IncompleteHead` with the offset of the head's first byte and the bytes received, direction becomes `Ended` |
| Connection ends mid-body of known length or chunked | `end` | `IncompleteBody` with bytes received, direction becomes `Ended` |
| Connection ends in an until-close body | `end` | `BodyEnd` with no trailers, direction becomes `Ended` (the close is how that body ends) |
| A checked arithmetic operation fails (unreachable by any input) | any module | `Error(Internal)`, direction `Terminal`. No panic. |

`Parser` never returns a `Result` from `push` or `end`: every failure is reported as an `Event`, per the Passive_Parser contract. There is no error type that crosses the public API as a Rust `Result`; `ParseError` and `Anomaly` are plain data inside `Event`.

## Testing Strategy

### Approach

- **Property-based tests** use `proptest`, at a minimum of 100 cases per property. Every property sets its count with `ProptestConfig::with_cases`: 256 cases for Properties 1, 2, 3, 5, 6, 7, 8, 9, 10, 11, 12, and 13, and 128 cases for Property 4, whose round trip prints and reparses whole conversations. Each test is tagged with a doc comment `Feature: mitm-logger-wire-http1, Property N: <title>` and the `**Validates: Requirements ...**` line from the design. Generators build only valid shapes directly (a `Field` strategy that produces a valid token name and a valid value, a chunk strategy that produces a valid size and payload), never filtering arbitrary strings after the fact, per `testing-with-port-doubles.md`.
- **A shared model** in `tests/support/mod.rs` builds wire bytes from a structured `Message` (head, fields, body or chunk list) so that Properties 1 through 7, 10, 11, and 13 generate a `Message`, render it once as the reference "single slice" bytes, and compare the parser's events against events computed from the `Message` directly (expected fields, expected framing, expected body bytes) rather than against a second parser. This avoids a model/implementation that could share the same bug as the parser being tested.
- **`canonical(events)`** merges consecutive `BodyData` events of one message, per the split-invariance interpretation, and is unit-tested on fixed examples in `tests/support/mod.rs` before the properties use it.
- **Unit and example tests** (`tests/examples.rs`) cover Requirement 2 criteria 6, 7, 8, and 10: an Interim 103 followed by a 200, a 101 switch naming `websocket`, a CONNECT 2xx tunnel, and an HTTP/1.0 exchange. An HTTP/1.0 request with no Content-Length has framing `None` and ends at once with `BodyEnd`. The response has no length header, so its framing is `UntilClose`, and `end` of the server direction emits `BodyEnd` (even when no body byte arrived, as `http10_response_closing_before_any_body_byte_has_empty_body` checks). `IncompleteBody` applies only to a body of known length or a chunked body. Unit tests beside the code in each module (`event.rs`, `head.rs`, `body.rs`, `framing.rs`, `parser.rs`, `print.rs`, `slice.rs`, `token.rs`) cover the scanner, the chunk grammar, the framing table, the gates, and the checked slicing helpers.
- **Conformance tests** (`tests/conformance.rs`) replay the wire bytes in `tests/vectors/`, which are written by hand from the examples of RFC 9112 sections 2.2, 3.2, 3.3, 4, 5.2, 6.2, 6.3, 7.1, 7.1.1, 7.1.2, and 7.1.3, and assert the exact field values, reason phrases, and chunk payloads the RFC text gives. No third-party HTTP library produced or checks them.
- **Regression tests** (`tests/regressions.rs`) replay every `tests/regressions/*.bin` file, whether a fuzz finding or a hand-written seed, in one `#[test]`. Each file is replayed into each direction alone, once whole and once one byte at a time, and a `.c2s.bin` and `.s2c.bin` pair is also replayed as one conversation in both orders. The test asserts no panic, `buffered_bytes()` within the bytes pushed, and a well-formed event sequence (every `BodyStart` eventually closed by `BodyEnd` or `IncompleteBody`, or ended by `Error`, and no event of a direction after its `Error`). A second test checks that the hand-written seeds are present.
- **Fuzzing**: `fuzz/fuzz_targets/http1.rs` takes its schedule from the input. Byte 0 picks the cut point that splits the rest into a client stream and a server stream, byte 1 picks which direction ends first, and each following byte picks a direction (bit 7) and a `push` size (the low seven bits plus one), so the corpus explores content, splitting, and interleaving together. It asserts that `push` and `end` return normally, that `buffered_bytes()` never exceeds the bytes pushed so far (the bound of Property 9), that no event of a direction follows an `Error` of that direction, and that the direction's state is `Terminal` once its `Error` has been emitted. CI runs it for 60 seconds with `-max_total_time=60 -timeout=10`, so a panic, an out-of-memory result, or a hang fails the run (Requirement 3 criterion 2). The committed seed corpus in `fuzz/corpus/http1` holds the conformance vectors (`c2s-*`, `s2c-*`), their request and response pairs (`conv-*`), and the regression files (`reg-*`). A failure that fuzzing finds becomes a `.bin` file in `tests/regressions/` and, when it is a logic error, a unit test beside the code, as `switch_keeps_a_direction_that_already_failed_terminal` in `parser.rs` did.
- **No integration test** exists in this spec: the crate has no network or filesystem behavior to integrate. The relay and http-capture specs add integration tests that exercise `mitm-http1` through a real connection.

### Requirements coverage

| Criteria | Verified by |
|---|---|
| 1.1 | Property 1 |
| 1.2, 1.3 | Review of the public API and the lint block; no runtime test possible for an absence of a capability |
| 1.4, 1.5 | Property 8 |
| 1.6 | Property 12 |
| 1.7 | Property 5 |
| 1.8 | Property 9, and the fuzz target |
| 1.9 | Property 4 |
| 1.10 | Property 2 |
| 1.11 | Property 10, Property 11 |
| 2.1, 2.2 | Property 5, and `tests/conformance.rs` |
| 2.3 | Property 6 |
| 2.4 | Property 7 |
| 2.5 | Property 3 |
| 2.6 | `tests/examples.rs::interim_response_then_final` |
| 2.7 | `tests/examples.rs::upgrade_to_websocket` |
| 2.8 | `tests/examples.rs::connect_tunnel` |
| 2.9 | Property 11 |
| 2.10 | `tests/examples.rs::http10_closes_after_one_response` |
| 2.11 | Property 5, Property 10 |
| 2.12 | Property 13 |
| 2.13 | Property 10 |
| 3.1 | Property 1, Property 2 (the property tests this criterion asks for) |
| 3.2 | `fuzz/fuzz_targets/http1.rs` and the CI step that runs it for 60 seconds |
| 3.3 | CI run of `cargo build --workspace`, `cargo test --workspace`, `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo xtask check`, plus every test above |

### Test locations

| Test | File |
|---|---|
| Property 1 | `crates/mitm-http1/tests/prop_split_invariance.rs` |
| Property 2 | `crates/mitm-http1/tests/prop_interleaving.rs` |
| Property 3 | `crates/mitm-http1/tests/prop_pairing.rs` |
| Property 4 | `crates/mitm-http1/tests/prop_roundtrip.rs` |
| Property 5 | `crates/mitm-http1/tests/prop_fields.rs` |
| Property 6 | `crates/mitm-http1/tests/prop_framing.rs` |
| Property 7 | `crates/mitm-http1/tests/prop_framing.rs` (chunked body case) |
| Property 8 | `crates/mitm-http1/tests/prop_never_panics.rs` (shares the terminal-state assertion helper) |
| Property 9 | `crates/mitm-http1/tests/prop_never_panics.rs` |
| Property 10 | `crates/mitm-http1/tests/prop_anomalies.rs` |
| Property 11 | `crates/mitm-http1/tests/prop_framing_errors.rs` |
| Property 12 | `crates/mitm-http1/tests/prop_memory.rs` |
| Property 13 | `crates/mitm-http1/tests/prop_truncation.rs` |
| Shared model, generators, `canonical` | `crates/mitm-http1/tests/support/mod.rs` |
| Conformance vectors | `crates/mitm-http1/tests/conformance.rs` |
| Interim, Upgrade, CONNECT, HTTP/1.0 examples | `crates/mitm-http1/tests/examples.rs` |
| Conformance wire bytes | `crates/mitm-http1/tests/vectors/` |
| Unit tests of the shared support code | `crates/mitm-http1/tests/support_unit.rs` (runs the tests in `support/mod.rs`) |
| Fuzz regressions | `crates/mitm-http1/tests/regressions.rs`, `crates/mitm-http1/tests/regressions/*.bin` |
| Fuzz target | `fuzz/fuzz_targets/http1.rs`, with the seed corpus in `fuzz/corpus/http1/` |
| Requirement 3 criterion 3 | `.github/workflows/ci.yml` (existing steps, which already run on pull requests to `main` and pushes to `main` on four runners) plus the `fuzz` job (`Fuzz http1`). `cargo fuzz` needs a nightly toolchain, so the job installs nightly and `cargo-fuzz` on one `ubuntu-24.04` runner and runs `cargo fuzz run http1 -- -max_total_time=60 -timeout=10` from the repository root. The four-runner matrix is unchanged. |

### Steering to review or update

Requirement 6 criteria 1 and 2 of the foundation spec call for steering when a spec's design.md completes, and criterion 3 calls for a review task in tasks.md. State when this design was synced:

| Document | Category | State and remaining work |
|---|---|---|
| `passive-parser-contract.md` | `project/` | Written with this design. Its Enforcement section says `cargo xtask check` already checks a Wire_Crate's dependency graph, which is not so (see Dependency rules). The review task corrects it and checks every rule against the finished code. |
| `testing-with-port-doubles.md` | `practices/code-quality/` | It already fixes the `fuzz/` layout (outside the Workspace, one target per crate, assert an invariant). It still says "No target exists yet". The review task updates that sentence and adds the shared-model pattern for testing a Passive_Parser without a second parser as oracle, plus the split and interleaving invariance technique. |
| `crate-map.md`, `glossary.md` | `project/` | Review only. Change them if the finished code adds a term or changes a layer rule. |

The crate map's note that the Passive_Parser contract is "written when that spec's design.md was completed" is satisfied by `passive-parser-contract.md`.
