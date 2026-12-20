# Wire parsing

| Part | State | Delivered by |
|---|---|---|
| The Passive_Parser contract | Built | [wire-http1](../.kiro/specs/mitm-logger-wire-http1/design.md) |
| `mitm-http1`: the HTTP/1.0 and HTTP/1.1 parser, its tests, and its fuzz target | Built | [wire-http1](../.kiro/specs/mitm-logger-wire-http1/design.md) (spec complete) |
| Attaching the parser to relayed bytes | Designed, not built | [relay](../.kiro/specs/mitm-logger-relay/design.md) (first request head only), http-capture (whole parser, requirements only) |
| `mitm-http2` (frames and HPACK), `mitm-ws`, `mitm-sse` | Planned | http2 and ws-sse (requirements only). The crates are empty placeholders. |

The parser is a library. No listener, command, or setting uses it, so `mitm-logger` does not parse anything today. The examples below were run against the code with a scratch program outside the Workspace.

## Why parsers are passive

MITM_Logger records traffic by relaying bytes unchanged and parsing a copy. A third-party HTTP library cannot do that: it terminates a message, rebuilds it, and sends its own version. So the project writes its parsers itself, as Passive_Parsers, with one property: **a parser turns bytes it is shown into events, and it can never stop the bytes themselves from reaching their peer.** A bug in a parser is then a reporting bug, never a relay bug.

The contract that every Wire_Crate follows is in [passive-parser-contract.md](../.kiro/steering/project/passive-parser-contract.md). In plain language:

- **One way in, one way out.** A parser has `push(direction, bytes, &mut events)` and `end(direction, &mut events)`. Both append to a list of events and return nothing. There is no method that returns bytes for a peer, and no error for a caller to handle before it forwards data.
- **No outside world.** A parser holds no socket, file, clock, or channel and has no `async` method. It depends on `bytes` only.
- **Events own their data.** Every event holds `Bytes` that outlive the input slice.
- **Each direction stands alone.** One direction's error never silences the other direction's events, so the events of a direction are the same whatever the interleaving of the two directions' input.
- **It never panics.** `#![forbid(unsafe_code)]`, and the lints `unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `unreachable`, `todo`, and `unimplemented` are denied at the crate root. An internal failure is reported as an `Internal` error and ends the direction.
- **It streams.** A parser holds only what completes the current line, head, or trailer block, plus input held while one direction waits for the other. A body is reported as it arrives, so memory does not grow with body size. `buffered_bytes()` lets a test check that bound.

## Using `mitm-http1`

```rust
use mitm_http1::{Direction, Parser};

let mut parser = Parser::new();
let mut events = Vec::new();
parser.push(Direction::ClientToServer, b"POST /items HTTP/1.1\nHost: example.com\r\nContent-Length : 5\r\n", &mut events);
parser.push(Direction::ClientToServer, b"\r\nhello", &mut events);
parser.push(Direction::ServerToClient, b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok", &mut events);
parser.end(Direction::ClientToServer, &mut events);
parser.end(Direction::ServerToClient, &mut events);
```

The events, in order, abbreviated:

```text
Anomaly      ClientToServer ordinal 0 offset 20  BareLineFeed
Anomaly      ClientToServer ordinal 0 offset 54  WhitespaceBeforeColon
RequestHead  ordinal 0, POST /items
BodyStart    ClientToServer 0, ContentLength(5)
BodyData     "hello"
BodyEnd      trailers: []
ResponseHead ordinal 0, status 200
BodyStart    ServerToClient 0, ContentLength(2)
BodyData     "ok"
BodyEnd      trailers: []
```

The parser accepted the bare LF and the space before the colon, noted each as an anomaly, and still framed the body with the length. The input was split at an arbitrary point, and the events are the same for any split (see "Testing").

### Offsets and ordinals

Every `offset` is a stream offset: the number of bytes of that direction before the byte involved, counting from 0 for the first byte pushed. A head's offset names the first byte of its start line, and an anomaly or error offset names the first deviating byte. In the example, the bare LF is the byte at offset 20, right after `POST /items HTTP/1.1`.

A message is named by a `MessageRef` with its direction and an ordinal that counts requests, and final responses, from 0. Response n answers request n. Interim responses and the 101 response use the ordinal of their request.

## Events

| Event | Meaning |
|---|---|
| `RequestHead`, `ResponseHead` | A head, with `raw` (every byte exactly as received) and fields that slice `raw`: method, target, version, status, reason, `Field { name, value }` list |
| `Interim` | An Interim_Response other than 101. It has no body and no `BodyEnd`. |
| `BodyStart` | A body begins, with its framing: `None`, `ContentLength(n)`, `Chunked`, or `UntilClose` |
| `BodyData` | Body bytes with Message_Framing removed. Consecutive events of one message mean the same as one merged event. |
| `BodyEnd` | The message is complete, with its Trailers when the body was chunked |
| `IncompleteBody`, `IncompleteHead` | A direction ended before a body or head was complete |
| `Upgrade`, `Tunnel` | A 101 answered a request that asked to upgrade, or a 2xx answered a CONNECT. HTTP/1.x parsing stops in both directions, and the event carries the offsets where the next parser starts. |
| `Anomaly` | A deviation from the protocol that leaves the framing certain. Parsing continues. |
| `Error` | A violation that leaves the framing undeterminable. That direction becomes terminal. |

Each message produces: head, `BodyStart`, zero or more `BodyData`, `BodyEnd`. A 101 or a CONNECT 2xx is a `ResponseHead` followed by `Upgrade` or `Tunnel`, with no body events.

`DirectionState` reports `Active`, `Ended`, `Terminal` (after an error), or `Switched` (after an upgrade or tunnel). It is for reports and tests. No caller needs it before relaying.

## Anomalies and errors

The two outcomes lead to opposite results for the rest of the connection, so the line between them matters:

- An **anomaly** means the input deviates but the parser can still say with certainty where the current message's body starts and ends. The deviation is reported once, and parsing goes on. Treating it as an error would discard a whole connection's capture over something harmless, such as the bare LF that real servers send.
- An **error** means two readings of the framing disagree. Guessing would desynchronize every later message, producing garbage instead of an incomplete capture. So the parser reports one error, with the offset of the first offending byte, and stops that direction.

An `Anomaly` carries an offset into the stream, not a copy of the bytes, and a head's `raw` keeps the deviating bytes exactly as received. Parsed fields are normalized only where the field documents it: for example, an obsolete line fold joins its lines with one space in `value`, and the original line breaks stay in `raw`.

Anomalies (`AnomalyKind`): `BareLineFeed`, `ObsoleteLineFolding`, `WhitespaceBeforeColon`, `InvalidFieldValueOctet`, `MissingReasonPhrase`, `LeadingEmptyLine`, `RepeatedContentLength`, `ContentLengthIgnored`, `ConflictingFramingHeaders`, `UnsolicitedUpgrade`, `ResponseWithoutRequest`.

Errors (`ErrorKind`): `InvalidRequestLine`, `InvalidStatusLine`, `InvalidVersion`, `InvalidLineEnding`, `InvalidFieldLine`, `AmbiguousFramingField`, `InvalidContentLength`, `ConflictingContentLength`, `ContentLengthWithChunked`, `UnsupportedTransferEncoding`, `InvalidChunkSize`, `ChunkSizeOverflow`, `InvalidChunkFraming`, `Internal`. The triggers and offsets of each are tabulated in the wire-http1 design, section "Anomaly and error kinds".

### The same input on both sides

The same fields fall on either side, depending on whether the message can have a body. A request with `Content-Length: 3` and `Transfer-Encoding: chunked` has two possible framings, so it is an error (`ContentLengthWithChunked`):

```text
Error  ClientToServer offset 36  ContentLengthWithChunked
```

and the request direction becomes `Terminal`. No `RequestHead` is reported for it, because the request framing is decided before the head is reported. The response direction is unaffected, and the response that follows is reported as normal, with a `ResponseWithoutRequest` anomaly since no request is left to pair. A response framing error is different: its `ResponseHead` is reported first and the `Error` follows it, because the response framing needs the paired request and is decided after the head is complete.

A response to HEAD, a 1xx, a 204, a 304, or a 2xx to CONNECT never has a body, so its framing is certain whatever its headers say. The same two fields on such a message are the anomaly `ConflictingFramingHeaders`, and parsing goes on.

## Tolerance decisions

The parser records what the peer transmitted. It does not correct it and does not reject it unless the framing is lost. These decisions follow from that, and the first two came out of the wire-http1 work:

- **Whitespace before the colon is recorded as received.** `Content-Length : 5` frames the message as `Content-Length: 5` would, and raises one `WhitespaceBeforeColon` anomaly for the field, the same as for any other field. The field bytes stay as received in `raw` and in `fields`, because a later record stores the original header bytes. A framing field is not an error on account of this whitespace. An error remains for a framing the parser cannot determine, such as `Transfer-Encoding` in an HTTP/1.0 message that can have a body (`AmbiguousFramingField`).
- **An unmatched 101 is an ordinary response.** A 101 that answers no request (the request direction closed first) has no request offset to report, so the parser emits `ResponseWithoutRequest`, gives it framing `None`, and does not switch. In the run above, the bytes after the 101 head are then read as HTTP, and the parser reports an `InvalidVersion` error for that direction. That ends capture of that direction and changes nothing for the relay, which passes the bytes through unchanged. It is neither switched nor logged specially. This differs from a 101 that answers a request with no `Upgrade` header: that one still switches, with an `UnsolicitedUpgrade` anomaly first, because the bytes after any 101 are no longer HTTP.
- **A leading empty line is skipped.** RFC 9112 says a server should ignore one. It is reported as `LeadingEmptyLine` and is not part of the head's `raw`.
- **Repeated equal `Content-Length` values** are an anomaly (`RepeatedContentLength`). Differing values are an error on a message with a body (`ConflictingContentLength`).
- **A request body without length headers has framing `None`.** A response with neither header is read until the server closes (`UntilClose`), and `end` for that direction emits `BodyEnd`.
- **Header values and names are bytes.** A byte outside VCHAR, obs-text, SP, and HTAB in a value is `InvalidFieldValueOctet`, once per field, and the bytes are still reported.

## Testing

`cargo test -p mitm-http1` runs everything below. The test files are in [crates/mitm-http1/tests](../crates/mitm-http1/tests).

| Layer | What it checks |
|---|---|
| Unit tests beside the code | The scanner, chunk grammar, framing table, gates, and the checked slicing helpers |
| Examples (`examples.rs`) | Fixed bytes in, exact events out |
| Property tests (`prop_*.rs`, `proptest`) | Split invariance, interleaving invariance, never-panics, bounded buffering, round trip through the pretty printer, framing, anomalies, framing errors, pairing, truncation, fields |
| Conformance vectors (`conformance.rs`, `tests/vectors`) | The message examples and the chunked coding of RFC 9112, written by hand, replayed whole, one byte at a time, and server direction first |
| Regressions (`regressions.rs`, `tests/regressions`) | Inputs that once failed |
| Fuzzing | `fuzz/fuzz_targets/http1.rs` |

Two properties carry the contract. **Split invariance:** for any way of slicing input into `push` calls, the events, with consecutive `BodyData` of one message merged, are the same. **Interleaving invariance:** for any order of the two directions' calls, each direction's events are the same. A pretty printer (`print_head`, `print_chunk`, `print_trailer`) re-creates bytes from events, which gives the round-trip property: parsing the printed events gives the same message structure, ignoring `raw`, offsets, and anomalies, and with deviations that only change form (folding, whitespace before the colon) replaced by their canonical form.

The fuzz target derives the interleaving from its input. It asserts that `push` and `end` return, that `buffered_bytes()` stays within the bytes pushed, and that no event of a direction follows its `Error`. A failure that fuzzing finds becomes a unit test beside the code. See [development.md](development.md) for the command.

## Planned parsers

`mitm-http2` (HTTP/2 frames and HPACK, with multiplexed stream tracking), `mitm-ws` (WebSocket frames and permessage-deflate), and `mitm-sse` (Server-Sent Events splitter) will follow the same contract. Each must have its own never-panics, split-invariance, and interleaving properties and a fuzz target. If one of them finds the contract wrong or incomplete, the contract is amended in the wire-http1 spec and `mitm-http1` is brought into line in the same change.
