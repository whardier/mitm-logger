# Requirements Document

## Introduction

MITM Logger (`mitm-logger`) is a local TLS-intercepting proxy that continuously records traffic for selected hosts and writes the captured traffic, as structured extract files, to a spool directory for a separate consumer tool to pick up and remove.

An earlier prototype of this project depended on third-party HTTP/2, HPACK, HTTP/1 and WebSocket libraries. None of them could passively observe a byte-exact relay, so every design needed workarounds around them. This spec restarts the Rust project with a different dependency strategy. The project writes its own lightweight, passive frame handlers for HTTP/1.0, HTTP/1.1, HTTP/2 (including HPACK and multiplexing), WebSocket, and Server-Sent Events. It keeps third-party dependencies for the parts that existing crates serve well: the async runtime, TLS, certificate generation, compression codecs, command-line parsing, configuration, and logging. The project accepts that the self-built protocol layer is a large maintenance commitment, and it therefore requires strong automated verification and a phased roadmap.

This document is self-contained. It carries forward every behavior of the earlier prototype that the project keeps, and it states them here in full.

The system works as follows:

- The proxy owns a persisted local root certificate authority, generates per-host leaf certificates quickly, and serves its root certificate from a special URL and from a command-line export so an operator can import it into a local key chain.
- For hosts on an allow list, the proxy terminates TLS from the client and opens exactly one upstream TLS connection for that client connection, offering the client's own server name and ALPN protocol list. The client is then given exactly the protocol the upstream server selected, so both sides always speak the same protocol. The proxy relays the decrypted bytes unchanged in both directions and captures by parsing a copy of them. It never pools connections and never translates between protocols. Every other host is tunneled untouched.
- On intercepted hosts the proxy captures complete HTTP exchanges over HTTP/1.0, HTTP/1.1, and HTTP/2 (with multiplexing), individual WebSocket messages (over HTTP/1.1 and over HTTP/2), individual Server-Sent Events, and per-connection session events. Every body, message, and event is recorded intact whatever its size. Responses are relayed as they arrive, and payload bytes beyond a fixed in-memory limit go to temporary spill files instead of being truncated.
- Records are grouped into batches. Each batch becomes one YAML file, optionally zstd-compressed, written to a temporary area and moved by an atomic same-filesystem rename into a ready area grouped by host, record kind, and UTC minute. A finalize journal lists each file as it lands.
- A separate consumer reads, ingests, and deletes the extract files without coordinating with the proxy. The proxy keeps no ingest state and never reads, moves, or removes a finalized file.

The project is written in Rust on the tokio runtime, as a hexagonal (ports and adapters) architecture over separately compilable crates, so that the capture and spool logic stays independent of the network, TLS stack, and filesystem.

## Glossary

- **MITM_Logger**: The complete proxy process defined by this specification, including all subsystems below.
- **Workspace**: The Cargo workspace at the repository root that contains every MITM_Logger crate.
- **Wire_Crate**: A Workspace crate that implements one wire protocol (HTTP/1.x, HTTP/2 with HPACK, or WebSocket) as a Passive_Parser, with no network or filesystem access.
- **Passive_Parser**: A Wire_Crate component that consumes a copy of the bytes flowing in one direction of one connection and emits typed events, without ever producing bytes that are sent to a peer.
- **Interceptor**: The subsystem that accepts client connections, terminates TLS from the client, opens one Paired_Upstream_Connection, relays decrypted bytes unchanged in both directions, and passes a copy of those bytes to the Capture_Engine.
- **Host_Filter**: The subsystem that decides, per connection, whether to intercept or tunnel, from the configured host allow list.
- **Capture_Engine**: The subsystem that drives Passive_Parsers and assembles their events into Records.
- **Spool_Writer**: The subsystem that groups Records into Batches, serializes each Batch as YAML, optionally compresses it, and writes it to the Spool through the Tmp_Area and an atomic move into the Ready_Area.
- **CA_Provider**: The subsystem that creates, loads, persists, and exports the root certificate authority, serves its certificate, and issues Leaf_Certificates.
- **Redactor**: The subsystem that replaces sensitive header values when redaction is enabled.
- **Consumer**: An external process, not part of MITM_Logger, that reads and removes Batch_Files, and removes directories, from the Ready_Area.
- **Domain_Core**: The Host_Filter, Capture_Engine, Spool_Writer, and Redactor.
- **Adapter**: A Workspace crate that performs network access, file and directory operations, certificate generation, clock reads, or timed waits: the Interceptor, the CA_Provider, the filesystem adapter, and the clock adapter.
- **Port**: An interface declared inside the Domain_Core and implemented by an Adapter: the proxy transport, the filesystem, and the clock.
- **Denied_Crate**: A crate that the dependency policy forbids anywhere in the resolved dependency graph: `h2`, `hyper`, `httparse`, `hpack`, `loona-hpack`, `tungstenite`, `tokio-tungstenite`, `fastwebsockets`, `hudsucker`, `http-mitm-proxy`, and any other library that provides HTTP/1, HTTP/2, HPACK, WebSocket, or MITM proxy functionality.
- **CA**: The root certificate authority key pair and self-signed certificate owned by CA_Provider.
- **CA_Fingerprint**: The SHA-256 hash of the DER encoding of the CA certificate, written as 64 lowercase hexadecimal characters without separators.
- **Leaf_Certificate**: A certificate for one intercepted host, signed by the CA.
- **Normalized_Host**: The target host that a client names when requesting a connection or sending a plaintext HTTP request through MITM_Logger, with any port removed, one trailing "." removed if present, and ASCII letters converted to lowercase. It comes from untrusted client input. The Normalized_Host of a Record is that of the connection or plaintext request from which the Record was captured.
- **Plain_DNS_Name**: A Normalized_Host that consists of one or more dot-separated non-empty labels made only of lowercase ASCII letters, ASCII digits, and hyphens, with a total length of at most 253 characters. IPv4 dotted-decimal literals are Plain_DNS_Names; IPv6 literals are not.
- **Tunnel**: To relay a connection's bytes without terminating TLS or observing plaintext.
- **Intercept**: To terminate TLS from the client, pair the client connection with one Paired_Upstream_Connection that offers the client's server name and ALPN_Protocol list, give the client the ALPN_Protocol that the upstream server selected, and observe the plaintext relayed unchanged between the two.
- **ALPN_Protocol**: A protocol identifier in the TLS Application-Layer Protocol Negotiation extension (RFC 7301), such as "http/1.1", "http/1.0", or "h2".
- **Byte_Exact_Relay**: A relay in which each peer receives exactly the bytes the other peer sent, with the same content and order, and with no re-encoding, re-framing, or reordering.
- **Intercepted_TLS_Connection**: A client connection that the Host_Filter intercepts and on which the Interceptor has completed the TLS handshakes with both the client and the Paired_Upstream_Connection.
- **Paired_Upstream_Connection**: The single upstream TLS connection that the Interceptor opens for one intercepted client connection and uses for that client connection only.
- **Session**: One intercepted client connection whose traffic the Capture_Engine parses: an Intercepted_TLS_Connection, or a plaintext proxy connection.
- **Session_Identifier**: The identifier that the Capture_Engine assigns to one Session, unique across every Session that MITM_Logger captures, including those captured before a restart, and distinct from every Connection_Identifier.
- **HTTP2_Stream**: One HTTP/2 stream (RFC 9113) of a Session that the Capture_Engine parses as HTTP/2, identified by its stream identifier.
- **Extended_CONNECT**: An HTTP/2 request whose `:method` pseudo-header field is CONNECT and that carries a `:protocol` pseudo-header field (RFC 8441).
- **Trailer**: A header field received after the body of an HTTP message, in an HTTP/1.1 chunked trailer section or in an HTTP/2 HEADERS frame that follows the message's first header block and ends the stream.
- **Interim_Response**: A response with a 1xx status code other than 101 that precedes the final response to a request.
- **Pushed_Exchange**: An HTTP/2 request and its response that the upstream server initiates with a PUSH_PROMISE frame.
- **Message_Framing**: The framing that carries an HTTP message body on the wire: the chunked transfer coding for HTTP/1.1, and the DATA frame headers and padding for HTTP/2.
- **Passive_Event**: A typed event that a Passive_Parser emits.
- **Record**: One captured unit that the Spool_Writer writes to the Spool as one Element: an HTTP_Record, a WS_Record, an SSE_Record, or a Session_Record.
- **HTTP_Record**: A Record describing one HTTP request/response exchange.
- **WS_Record**: A Record describing one WebSocket event: a connection open, a single Data_Message, or a connection close.
- **SSE_Record**: A Record describing one SSE_Stream event: the stream open, a single SSE_Event, or the stream close.
- **Session_Record**: A Record describing one event of a Session: its open, an HTTP/2 SETTINGS frame, an HTTP/2 GOAWAY frame, a protocol switch, or its close.
- **SSE_Stream**: One intercepted HTTP response whose Content-Type media type, compared case-insensitively with parameters ignored, is text/event-stream and whose Content-Encoding header lists no coding other than a Decodable_Coding or identity (or no coding other than identity while Content_Decoding is disabled), together with the request that it answers.
- **SSE_Body**: The response body of an SSE_Stream after removal of Message_Framing and of every Decodable_Coding that its Content-Encoding header lists.
- **SSE_Event**: A run of bytes of an SSE_Body, from the start of the SSE_Body or the end of the previous SSE_Event up to and including the next blank line. A line ends at CRLF, LF, or CR, a CR immediately followed by an LF is one line ending, and a blank line is a line ending that directly follows another line ending or the start of the SSE_Event.
- **Connection_Identifier**: The identifier that the Capture_Engine assigns to one intercepted WebSocket connection or SSE_Stream, unique across every WebSocket connection and SSE_Stream that MITM_Logger captures, including those captured before a restart.
- **Data_Message**: One complete text or binary WebSocket message after reassembly of its fragmented frames, including a message with a zero-byte payload. Ping, pong, and close control frames are not Data_Messages.
- **Capture_Time**: The UTC time, read through the clock port, at which the Interceptor observed the event that a Record describes, as defined in Requirement 14 criterion 4, Requirement 15 criterion 8, Requirement 16 criterion 9, and Requirement 17 criterion 7.
- **Record_Identifier**: The unique identifier of a Record, stored in the Record's Element and formed as specified in Requirement 20.
- **Element**: The YAML mapping in a Batch_File that holds one Record.
- **Batch**: An ordered list of the Elements of one Batch_Key that the Spool_Writer writes to one file in the Tmp_Area and moves into the Ready_Area as one Batch_File. A Batch opens when its first Element is appended.
- **Batch_Key**: The grouping that selects a Record's Batch: each WebSocket connection for its WS_Records, each SSE_Stream for its SSE_Records, each Session for its Session_Records, and each Normalized_Host for its HTTP_Records.
- **Batch_File**: The file that holds one Batch as one YAML document, zstd-compressed where compression is enabled, named with the Batch_Identifier and the extension ".yaml" or ".yaml.zst".
- **Batch_Identifier**: The unique name of a Batch, equal to its Batch_File name with the extension removed.
- **Batch_Open_Time**: The UTC time, read through the clock port, at which the first Element was appended to a Batch, replaced by the Batch_Open_Time of the same Batch_Key's previous Batch in the same run when the reading is earlier, so that Batch_Open_Times are non-decreasing per Batch_Key.
- **Batch_Record_Limit**: The configured maximum number of Elements in one Batch; 1,000 when none is configured.
- **Batch_Age_Limit**: The configured maximum time, in whole seconds, from the first Element appended to a Batch until the Batch is finalized; 60 seconds when none is configured.
- **Finalize**: To close a Batch to further Elements so that its Batch_File can be completed and moved into the Ready_Area.
- **Spool**: The root directory at the configured Spool path that contains the Tmp_Area, the Ready_Area, and the Journal_Directory.
- **Tmp_Area**: The `tmp` subdirectory of the Spool, a single flat directory that holds in-progress Batch_Files and Spill_Files; a Consumer ignores it.
- **Ready_Area**: The `ready` subdirectory of the Spool and every directory and file beneath it; a Consumer reads only from here.
- **Host_Directory**: A directory directly under the Ready_Area root whose name derives from one Normalized_Host.
- **Kind_Directory**: A directory directly under a Host_Directory, named "http", "ws", "sse", or "session".
- **Time_Bucket**: The leaf directory `<Kind_Directory>/<YYYYMMDD>/<HH>/<MM>` that covers one UTC minute, with every numeric field zero-padded to its full width.
- **Finalize_Time**: The UTC time that selects a Batch_File's Time_Bucket, defined in Requirement 22.
- **Seal_Grace_Period**: The fixed period of 5 seconds after the end of a Time_Bucket's UTC minute.
- **Sealed_Time_Bucket**: A Time_Bucket for which the system clock reads later than the start of its UTC minute plus 60 seconds plus the Seal_Grace_Period.
- **Graceful_Shutdown**: An exit in which MITM_Logger runs its shutdown handling; an abrupt termination (SIGKILL, an unhandled crash or panic, or an out-of-memory kill) is not a Graceful_Shutdown.
- **In_Memory_Payload_Limit**: The fixed number of bytes, 16 MiB (16,777,216 bytes), of one captured payload that MITM_Logger holds in memory before it keeps further bytes of that payload in Spill_Files.
- **Spill_File**: A file in the Tmp_Area that holds bytes of one captured payload beyond the In_Memory_Payload_Limit until MITM_Logger deletes it.
- **Redacted_Header_Names**: The configured list of header names whose values the Redactor replaces; by default Authorization, Cookie, Set-Cookie, and Proxy-Authorization.
- **Redaction_Marker**: The fixed value that the Redactor writes in place of each redacted header value, identical regardless of the original value's content or length.
- **Content_Decoding**: The configurable behavior, enabled by default, in which the Capture_Engine removes the Content-Encoding of captured HTTP bodies before recording them.
- **Decodable_Coding**: One of the content codings gzip, deflate, br, and zstd.
- **Journal_Directory**: The `journal` subdirectory of the Spool.
- **Journal_File**: The file `journal/finalized.log` in the Spool, to which MITM_Logger appends one Journal_Line for each Batch_File it moves into the Ready_Area.
- **Rotated_Journal_File**: A former Journal_File renamed by built-in rotation to `finalized.log.<YYYYMMDDTHHMMSSZ>` in the Journal_Directory, with a numeric suffix added when that name already exists.
- **Journal_Line**: The path of one Batch_File relative to the Spool path, using "/" as the separator, followed by one LF byte.
- **Config_File**: The persisted MITM_Logger configuration file.
- **Milestone**: One numbered phase of the roadmap in Requirement 30.

## Requirements

### Requirement 1: Workspace setup and architecture

**User Story:** As a maintainer, I want a clean Cargo workspace with one crate per concern and a hexagonal structure, so that protocol handlers and domain logic can be developed, tested, and fuzzed independently of the network stack.

#### Acceptance Criteria

1. THE Workspace SHALL contain a binary crate named `mitm-logger` and library crates for each of: HTTP/1.x (`mitm-http1`), HTTP/2 with HPACK (`mitm-http2`), WebSocket (`mitm-ws`), Server-Sent Events (`mitm-sse`), the Capture_Engine and Record types (`mitm-capture`), the Spool_Writer (`mitm-spool`), the Redactor and Host_Filter (`mitm-policy`), the CA_Provider (`mitm-ca`), and the Interceptor (`mitm-intercept`).
2. THE Workspace SHALL declare one Rust edition, one minimum supported Rust version, and one shared dependency version table in the root `Cargo.toml`, and every member crate SHALL inherit them.
3. THE Wire_Crates SHALL declare `#![forbid(unsafe_code)]` and SHALL depend on no crate that performs network or filesystem access.
4. THE MITM_Logger SHALL have all first-party source code compiled into its executable written in Rust, running on the tokio runtime.
5. THE Domain_Core SHALL define the proxy transport, the filesystem, and the clock as Ports, and SHALL route every network access, file or directory operation, current-time read, and timed wait through those Ports instead of calling the standard library or tokio facilities directly.
6. THE Domain_Core crates SHALL have no direct or transitive dependency on any Adapter crate or on the binary crate, and the binary crate SHALL be the only crate that constructs Adapters and connects them to Ports.
7. THE Domain_Core crates SHALL be constructible and testable with in-memory test doubles for the three Ports, such that Domain_Core tests open no network socket, create no file on disk, and read no system clock.
8. THE MITM_Logger SHALL build as exactly one executable per supported target, where the supported targets are Linux (x86_64 and aarch64) and macOS (x86_64 and aarch64).
9. WHEN the executable starts on a supported target with a configured CA path, Spool path, and listen address, THE MITM_Logger SHALL start and accept proxy connections with no language interpreter, virtual machine, or separately installed runtime, loading no shared library other than the operating system's C runtime and system libraries.
10. WHEN `cargo build --workspace`, `cargo test --workspace`, `cargo fmt --check`, and `cargo clippy --workspace --all-targets -- -D warnings` run on a clean checkout, THE Workspace SHALL complete each command with exit status zero.
11. THE Workspace SHALL keep build output in `target/` and scratch material in `tmp/`, and both directories SHALL be excluded from version control.

### Requirement 2: Dependency policy

**User Story:** As a maintainer, I want the protocol layer to stay self-built, so that we control byte-level behavior and avoid re-encoding by third-party libraries.

#### Acceptance Criteria

1. THE Workspace SHALL contain no Denied_Crate anywhere in its resolved dependency graph, including transitive dependencies.
2. THE Workspace SHALL enforce criterion 1 with a committed `cargo-deny` configuration that lists every Denied_Crate in its ban list, and CI SHALL fail when `cargo deny check bans` reports a violation.
3. THE Workspace SHALL permit direct dependencies only for these purposes: the async runtime (`tokio`, `tokio-util`), byte buffers (`bytes`), TLS (`rustls`, `tokio-rustls`, `rustls-platform-verifier`), certificate generation and parsing (`rcgen` and its X.509 helpers), compression codecs (`flate2`, `brotli`, `zstd`), command-line parsing, configuration parsing, structured logging, file-system primitives for no-replace rename and durable flush, and test tooling.
4. THE Workspace SHALL commit a per-crate allow list of direct dependencies, and WHEN a change adds a direct dependency that is absent from the allow list of its crate, CI SHALL fail.
5. THE Spool_Writer SHALL write YAML with a first-party emitter and SHALL NOT depend on a YAML library outside test code.
6. IF a required capability is available only from a Denied_Crate, THEN THE maintainers SHALL implement the capability inside a Workspace crate rather than add the Denied_Crate.

### Requirement 3: Passive parser contract

**User Story:** As a maintainer, I want every protocol handler to follow one contract, so that a parsing bug can never alter or break the traffic being relayed.

#### Acceptance Criteria

1. THE Passive_Parser SHALL accept input as arbitrary byte slices of any length, including one byte at a time, and SHALL emit the same Passive_Events regardless of how the input is split.
2. THE Passive_Parser SHALL be a synchronous state machine that performs no I/O and holds no reference to a socket, a file, or a clock.
3. THE Passive_Parser SHALL NOT produce any bytes intended for either peer.
4. WHEN the Passive_Parser receives input that violates its protocol, THE Passive_Parser SHALL emit one error event describing the violation and the byte offset, and SHALL then enter a terminal state in which it ignores further input.
5. IF a Passive_Parser enters its terminal state, THEN THE Interceptor SHALL continue the Byte_Exact_Relay for that connection without interruption.
6. THE Passive_Parser SHALL bound its memory use by a configurable limit on buffered header bytes and a configurable limit on any other buffered state, and WHEN a limit is exceeded, THE Passive_Parser SHALL emit an error event naming the limit and enter its terminal state.
7. THE Passive_Parser SHALL emit header names and values as byte sequences in received order, preserving name case and repeated fields.
8. THE Passive_Parser SHALL never panic on any input.
9. FOR ALL valid byte streams, THE Passive_Parser SHALL emit Passive_Events from which the original message structure (start line or frame headers, field order, and body boundaries) can be reconstructed without loss.

### Requirement 4: HTTP/1.0 and HTTP/1.1 parsing

**User Story:** As an ingest author, I want complete HTTP/1.x exchanges, so that I can reconstruct requests and responses from any client or server.

#### Acceptance Criteria

1. WHEN the HTTP/1.x Passive_Parser receives a request line and header block, THE Passive_Parser SHALL emit a request-head event containing the method, request target, version ("HTTP/1.0" or "HTTP/1.1"), and every header field.
2. WHEN the HTTP/1.x Passive_Parser receives a status line and header block, THE Passive_Parser SHALL emit a response-head event containing the version, status code, reason phrase, and every header field.
3. THE HTTP/1.x Passive_Parser SHALL determine the body length of each message by RFC 9112 section 6: no body for responses to HEAD and for 1xx, 204, and 304 responses, chunked transfer coding, Content-Length, and read-until-close.
4. WHEN a message uses the chunked transfer coding, THE HTTP/1.x Passive_Parser SHALL emit body data events with chunk framing removed, and SHALL emit every Trailer field after the last chunk.
5. WHEN a client sends several requests on one connection, THE HTTP/1.x Passive_Parser SHALL pair each response with its request in order, including requests that a client pipelines.
6. WHEN a server sends an Interim_Response, THE HTTP/1.x Passive_Parser SHALL emit it as an interim event associated with the pending request.
7. WHEN a response with status 101 follows a request that carries an Upgrade header, THE HTTP/1.x Passive_Parser SHALL emit an upgrade event naming the upgraded protocol and SHALL stop parsing HTTP/1.x on that connection.
8. WHEN a CONNECT request receives a 2xx response, THE HTTP/1.x Passive_Parser SHALL emit a tunnel event and SHALL stop parsing HTTP/1.x on that connection.
9. IF a message carries both a Content-Length header and a chunked Transfer-Encoding, or carries conflicting Content-Length values, THEN THE HTTP/1.x Passive_Parser SHALL emit an error event and enter its terminal state.
10. THE HTTP/1.x Passive_Parser SHALL accept HTTP/1.0 messages, including connections that close after one response.
11. THE HTTP/1.x Passive_Parser SHALL accept bare LF line endings, obsolete line folding, and header names of any case, and SHALL preserve them in its events.
12. WHEN the connection ends before a message body is complete, THE HTTP/1.x Passive_Parser SHALL emit an incomplete-body event carrying the number of body bytes received.

### Requirement 5: HPACK and HTTP/2 framing

**User Story:** As an ingest author, I want HTTP/2 frames and header blocks decoded faithfully, so that I can see exactly what each peer sent.

#### Acceptance Criteria

1. WHEN the HTTP/2 Passive_Parser receives the 24-byte client connection preface `PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n`, THE Passive_Parser SHALL accept it and begin frame parsing, and IF the preface is absent or wrong, THEN THE Passive_Parser SHALL emit an error event and enter its terminal state.
2. THE HTTP/2 Passive_Parser SHALL decode every frame type defined in RFC 9113 (DATA, HEADERS, PRIORITY, RST_STREAM, SETTINGS, PUSH_PROMISE, PING, GOAWAY, WINDOW_UPDATE, CONTINUATION) and SHALL emit each unknown frame type as an opaque frame event.
3. THE HTTP/2 Passive_Parser SHALL remove padding and priority fields from frames and SHALL emit the remaining payload.
4. THE HPACK decoder SHALL decode header blocks per RFC 7541, including the static table, the dynamic table with size updates, and Huffman-coded strings, and SHALL emit header fields as ordered pairs of byte sequences without merging, splitting, or reordering them.
5. THE HTTP/2 Passive_Parser SHALL keep one HPACK decoder per direction of each connection, SHALL feed it header blocks in the order received on the wire, and SHALL join CONTINUATION frames to their HEADERS or PUSH_PROMISE frame before decoding.
6. IF an HPACK header block cannot be decoded, THEN THE HTTP/2 Passive_Parser SHALL emit an error event identifying the stream and enter its terminal state, because later header blocks cannot be decoded without the lost table state.
7. THE HPACK decoder SHALL reject any input that would make its dynamic table or a decoded string exceed the configured limits.
8. THE HTTP/2 Passive_Parser SHALL accept the unencrypted cleartext form of HTTP/2 (prior knowledge and the h2c upgrade) with the same frame parsing as the TLS form.
9. FOR ALL header lists, encoding with a test-only HPACK encoder and then decoding SHALL return the original list (round trip).

### Requirement 6: HTTP/2 multiplexing and stream tracking

**User Story:** As an ingest author, I want concurrent HTTP/2 streams assembled into separate exchanges, so that multiplexed traffic is recorded correctly.

#### Acceptance Criteria

1. THE HTTP/2 Passive_Parser SHALL track each stream through the states of RFC 9113 section 5.1 and SHALL emit a stream-open event, a stream-end event, and a reset event when they occur.
2. WHILE several streams are open on one connection, THE HTTP/2 Passive_Parser SHALL keep each stream's headers, body data, and Trailers separate and SHALL emit Passive_Events tagged with the stream identifier.
3. WHEN a stream carries a request HEADERS frame and later a response HEADERS frame, THE HTTP/2 Passive_Parser SHALL pair them as one exchange by stream identifier.
4. WHEN the upstream server sends a PUSH_PROMISE frame, THE HTTP/2 Passive_Parser SHALL associate the promised stream with the request headers in the PUSH_PROMISE and SHALL emit it as a Pushed_Exchange, with the promised stream identifier and the identifier of the stream that carried the PUSH_PROMISE frame.
5. WHEN either peer sends a SETTINGS, GOAWAY, PING, or WINDOW_UPDATE frame, THE HTTP/2 Passive_Parser SHALL emit a connection-level event with the decoded fields, including setting identifiers that the parser does not recognize.
6. WHEN a SETTINGS frame changes SETTINGS_HEADER_TABLE_SIZE, THE HTTP/2 Passive_Parser SHALL apply the new limit to the HPACK decoder for the direction that the setting governs.
7. WHEN a stream carries an Extended_CONNECT request with a `:protocol` pseudo-header of "websocket" and the response status is 2xx, THE HTTP/2 Passive_Parser SHALL emit a stream-upgrade event.
8. THE HTTP/2 Passive_Parser SHALL track flow-control windows for observation only, and SHALL NOT enforce them or send WINDOW_UPDATE frames.
9. IF a peer violates a framing rule (frame size, stream identifier parity, invalid state transition), THEN THE HTTP/2 Passive_Parser SHALL emit an error event with the stream identifier and the rule, and SHALL continue only when the violation affects a single stream and leaves connection state intact.
10. WHEN an RST_STREAM frame, or a GOAWAY frame whose last stream identifier is lower than a stream's identifier, ends a stream, THE HTTP/2 Passive_Parser SHALL emit a stream-failure event naming the frame type, the error code, and which peer sent the frame.

### Requirement 7: WebSocket parsing

**User Story:** As an ingest author, I want each WebSocket message observed exactly as sent, so that I can inspect long-lived socket traffic.

#### Acceptance Criteria

1. THE WebSocket Passive_Parser SHALL decode frames per RFC 6455, including the FIN bit, the RSV bits, the opcode, the 7-bit, 16-bit, and 64-bit payload lengths, and the masking key, and SHALL unmask payloads sent by clients.
2. THE WebSocket Passive_Parser SHALL reassemble fragmented messages from a first frame and its continuation frames, and SHALL accept control frames (ping, pong, close) that arrive between fragments.
3. THE WebSocket Passive_Parser SHALL emit text and binary payload bytes unchanged, and SHALL NOT reject a text message because its payload is invalid UTF-8.
4. WHERE the handshake negotiated the `permessage-deflate` extension (RFC 7692), THE WebSocket Passive_Parser SHALL inflate each compressed message using the negotiated parameters, including context takeover, and WHEN inflation fails, THE WebSocket Passive_Parser SHALL emit the message bytes as received with an inflation-failure flag and an error description, and SHALL do the same for later messages of the same direction because that compression context is lost.
5. WHEN a close frame is received, THE WebSocket Passive_Parser SHALL emit a close event with the status code and reason bytes.
6. THE WebSocket Passive_Parser SHALL accept RSV bits and unknown extensions without error, because MITM_Logger only observes the connection.
7. IF a frame is malformed (a control frame longer than 125 bytes, a fragmented control frame, or an unknown opcode), THEN THE WebSocket Passive_Parser SHALL emit an error event and enter its terminal state.
8. THE WebSocket Passive_Parser SHALL accept its input from a connection after an HTTP/1.1 upgrade and from the concatenated DATA payloads of one HTTP/2 stream in each direction.

### Requirement 8: Server-Sent Events splitting

**User Story:** As an ingest author, I want an SSE stream split into events exactly, so that I can rebuild the response body and process events incrementally.

#### Acceptance Criteria

1. THE SSE splitter SHALL be a synchronous state machine with the Passive_Parser properties of Requirement 3.
2. THE SSE splitter SHALL find SSE_Event boundaries from the SSE_Body byte sequence alone, so that the bytes and number of events do not depend on how the SSE_Body is split across network reads, chunks, or decoder outputs.
3. THE SSE splitter SHALL treat an SSE_Event as complete when its terminating blank line is an LF or a CRLF, a CR followed by an SSE_Body byte other than LF (that byte begins the next SSE_Event), or a CR that is the last byte of the SSE_Body.
4. WHEN a CR is the last byte of one read and an LF is the first byte of the next, THE SSE splitter SHALL treat them as one CRLF line ending within the same SSE_Event.
5. FOR ALL SSE_Bodies, concatenating the emitted SSE_Event bytes in order, followed by the trailing bytes emitted at the end of the SSE_Body, SHALL reproduce the SSE_Body byte for byte, however the SSE_Body was split across reads (round-trip property).

### Requirement 9: Certificate authority persistence

**User Story:** As an operator, I want a stable local root CA that survives restarts, so that I trust one certificate once.

#### Acceptance Criteria

1. WHEN MITM_Logger starts and neither the CA key file nor the CA certificate file exists at the configured CA path, THE CA_Provider SHALL, before MITM_Logger accepts any proxy connection, generate a CA with a new key pair and a self-signed certificate marked as a CA permitted to sign certificates, valid for 10 years from the generation time.
2. WHEN the CA_Provider generates a CA, THE CA_Provider SHALL persist the key and the certificate to files at the configured CA path, creating the directory with owner-only access if it does not exist, and creating the key file readable and writable by the owner only.
3. WHEN MITM_Logger starts and both files exist, THE CA_Provider SHALL load the existing CA before MITM_Logger accepts any proxy connection, without generating a replacement and without modifying either file, so that the CA_Fingerprint after startup equals the fingerprint of the certificate file before startup.
4. IF exactly one of the two files exists, either file cannot be read or parsed, the key does not match the certificate, the certificate is not valid at the current time, or generating or persisting a new CA fails, THEN THE MITM_Logger SHALL write an error naming the configured CA path and the cause, exit with a non-zero status without accepting any proxy connection, and leave every CA file that existed before startup unmodified without generating a replacement.
5. IF the existing CA key file grants any permission to group or other users, THEN THE MITM_Logger SHALL write an error naming the file and its permissions, exit with a non-zero status without accepting any proxy connection, and leave the file and its permissions unchanged.
6. THE Config_File SHALL define the CA path, with a documented default under the user's configuration directory.

### Requirement 10: Certificate export and trust installation

**User Story:** As an operator, I want to fetch the root certificate from a special URL or the command line, so that I can import it into my local key chain.

#### Acceptance Criteria

1. WHEN a plain HTTP GET request addressed directly to the proxy listen address, rather than forwarded through the proxy to another host, targets the configured certificate path, THE CA_Provider SHALL respond with status 200 and a body that is exactly one PEM certificate block holding the CA certificate and no private key material.
2. WHEN a plain HTTP GET request addressed directly to the proxy listen address targets the root path "/", THE CA_Provider SHALL respond with status 200 and a plain text body containing the configured certificate path and the CA_Fingerprint, and no certificate or private key material.
3. THE MITM_Logger SHALL render the CA_Fingerprint identically in the startup log entry, the root path response, and the `ca fingerprint` command output.
4. WHEN the user runs `mitm-logger ca export` with an optional output file argument, THE MITM_Logger SHALL write the CA certificate in PEM form to that file or to standard output, write no private key material, and exit with status zero.
5. WHEN the user runs `mitm-logger ca export --format der`, THE MITM_Logger SHALL write the CA certificate in DER form.
6. WHEN the user runs `mitm-logger ca fingerprint`, THE MITM_Logger SHALL print the CA_Fingerprint and exit with status zero.
7. WHEN the CA_Provider has loaded or generated the CA during startup, THE MITM_Logger SHALL write one startup log entry containing the CA_Fingerprint and the certificate retrieval URL, formed from the http scheme, the proxy listen address, and the configured certificate path, before it accepts its first proxied connection.
8. IF a direct request uses a method other than GET, or targets a path other than "/" and the configured certificate path, THEN THE CA_Provider SHALL respond with an error status and a body that contains no certificate data.
9. THE MITM_Logger SHALL write no Record for any request addressed directly to the proxy listen address and answered by the CA_Provider.
10. WHEN the user runs `mitm-logger ca export` or `mitm-logger ca fingerprint` and no CA exists at the configured CA path, THE MITM_Logger SHALL generate and persist one as specified in Requirement 9 before producing output.

### Requirement 11: Leaf certificate issuance

**User Story:** As an operator, I want certificates created quickly per host, so that intercepted connections start without noticeable delay.

#### Acceptance Criteria

1. WHEN the Interceptor terminates TLS for an intercepted host, THE CA_Provider SHALL supply a Leaf_Certificate that is signed by the CA, names the host as a subject alternative name (a DNS name for a host name, an IP address for an IP literal), is valid at the time of the handshake, and has a validity period of at most 397 days, so that a client that trusts the CA certificate completes the handshake without a certificate error.
2. THE CA_Provider SHALL cache Leaf_Certificates in memory by Normalized_Host and SHALL issue at most one certificate per host while a cached certificate remains valid.
3. WHEN several connections request a certificate for the same uncached host at the same time, THE CA_Provider SHALL issue one certificate and return it to all of them.
4. THE CA_Provider SHALL bound the certificate cache size by a configurable limit and SHALL evict the least recently used entry when the limit is reached.
5. IF the CA_Provider fails to supply a Leaf_Certificate for an intercepted host, THEN THE Interceptor SHALL close that client connection and any Paired_Upstream_Connection opened for it, produce no Record for that connection, write an error naming the host, and continue handling other connections.

### Requirement 12: TLS interception, protocol mirroring, and byte-exact relay

**User Story:** As an operator, I want each intercepted connection to use exactly the protocol the upstream server selected and to pass through unchanged, so that clients and servers behave as they would without the proxy and MITM Logger only observes.

#### Acceptance Criteria

1. WHEN the Host_Filter intercepts a connection and the client sends a TLS ClientHello, THE Interceptor SHALL, before completing the TLS handshake with the client, open exactly one Paired_Upstream_Connection to the target host that offers the server name from the client's ClientHello (none when the client sent none) and the client's ALPN_Protocol list in the same order (none when the client sent none).
2. WHEN the upstream TLS handshake completes, THE Interceptor SHALL complete the client handshake with a Leaf_Certificate and exactly the ALPN_Protocol that the upstream server selected, or with no ALPN_Protocol when the upstream server selected none.
3. THE Interceptor SHALL carry all traffic of each Intercepted_TLS_Connection over its Paired_Upstream_Connection only, with no connection pooling, no sharing of an upstream connection between client connections, no protocol upgrade or downgrade initiated by MITM_Logger, and no translation between HTTP/1.x and HTTP/2.
4. WHILE an Intercepted_TLS_Connection is open, THE Interceptor SHALL provide a Byte_Exact_Relay between the client and the Paired_Upstream_Connection, including HTTP/1.x Message_Framing, HTTP/2 frames, HPACK-encoded header blocks, SETTINGS frames, flow-control updates, WebSocket frames, and all headers including hop-by-hop headers.
5. THE Interceptor SHALL pass a copy of each relayed chunk, tagged with its direction, to the Capture_Engine, and THE Capture_Engine SHALL produce the Records of an Intercepted_TLS_Connection only by parsing that copy.
6. THE Interceptor SHALL forward each chunk to its peer without waiting for the Capture_Engine to process the copy.
7. WHILE the Interceptor relays an HTTP body, THE Interceptor SHALL forward the body bytes as they arrive, so that each byte reaches the receiving peer within 1 second of the Interceptor receiving it while that peer is accepting data.
8. WHEN the upstream server selects "http/1.1" or "http/1.0", or selects no ALPN_Protocol, THE Capture_Engine SHALL parse the Intercepted_TLS_Connection as HTTP/1.x.
9. WHEN the upstream server selects "h2", THE Capture_Engine SHALL parse the Intercepted_TLS_Connection as HTTP/2.
10. IF the upstream server selects an ALPN_Protocol other than "http/1.1", "http/1.0", and "h2", THEN THE Interceptor SHALL relay the connection as in criterion 4, THE Capture_Engine SHALL produce no Record for it, and THE MITM_Logger SHALL write a log entry naming the host and the selected ALPN_Protocol.
11. IF opening the Paired_Upstream_Connection fails, its TLS handshake fails, or the client handshake fails, THEN THE Interceptor SHALL close the client connection and any Paired_Upstream_Connection opened for it, write a log entry naming the host and the failure cause, and produce no Record for that connection.
12. WHEN the Interceptor completes the TLS handshake of a Paired_Upstream_Connection, THE Interceptor SHALL verify the upstream certificate chain against the operating system trust store and the server name it offered, or the target host when it offered none.
13. WHERE an upstream CA file is configured, THE Interceptor SHALL also trust every certificate in that PEM file as a trust anchor when verifying upstream servers.
14. IF the configured upstream CA file cannot be read or contains no PEM certificate, THEN THE MITM_Logger SHALL write an error naming the file and exit at startup with a non-zero status without accepting any connection.
15. IF verifying an upstream certificate fails, THEN THE Interceptor SHALL treat the connection as a failed handshake under criterion 11 and name the verification failure in the log entry.
16. THE MITM_Logger SHALL provide no configuration that disables upstream certificate verification.
17. IF a Passive_Parser or the Capture_Engine cannot parse the relayed bytes of an Intercepted_TLS_Connection, THEN THE Interceptor SHALL continue the Byte_Exact_Relay until either side closes the connection, and then close the other side.
18. IF a Passive_Parser or the Capture_Engine cannot parse the relayed bytes of an Intercepted_TLS_Connection, THEN THE Capture_Engine SHALL write a log entry naming the host and the parse error, keep every Record already produced for that connection, produce the failure HTTP_Record of each exchange in progress as in Requirement 14 criteria 3 and 6, produce the close WS_Record of each open WebSocket and the close SSE_Record with end reason capture error of each open SSE_Stream, produce the close Session_Record with end reason capture stopped, and produce no further Record for that connection.

### Requirement 13: Host selection, tunneling, and plaintext proxying

**User Story:** As an operator, I want to intercept only named services, so that unrelated traffic passes untouched and unrecorded.

#### Acceptance Criteria

1. WHERE a host allow list with at least one non-blank entry is configured, WHEN a client requests a connection to a target host whose Normalized_Host, compared case-insensitively against each entry with surrounding whitespace removed, equals a listed host or ends with "." followed by a listed host, THE Host_Filter SHALL intercept the connection (for a listed host example.com, the targets example.com, EXAMPLE.com:8443, example.com., and api.eu.example.com match, and badexample.com and example.com.net do not).
2. WHERE a host allow list with at least one non-blank entry is configured, WHEN a client requests a connection to a target host that matches no entry, THE Host_Filter SHALL Tunnel the connection.
3. WHERE no allow list is configured or the allow list contains only blank entries, WHEN a client requests a connection, THE Host_Filter SHALL intercept the connection.
4. WHILE a connection is tunneled, THE MITM_Logger SHALL relay its bytes unmodified in both directions, so that the client receives the upstream server's own certificate and no certificate signed by the CA.
5. WHEN the Host_Filter tunnels a connection, THE Spool_Writer SHALL write no Record for it to the Tmp_Area or the Ready_Area and SHALL create no directory in the Ready_Area for it.
6. IF a non-blank allow list entry, with surrounding whitespace removed, is not a dot-separated sequence of non-empty labels made only of ASCII letters, digits, and hyphens with a total length of at most 253, THEN THE MITM_Logger SHALL exit at startup with a non-zero status and an error naming the entry, before accepting any connection.
7. WHEN a client sends a plaintext HTTP request in absolute form through MITM_Logger to an intercepted host, THE Interceptor SHALL forward it to the target host with the same HTTP/1.x version the client used, without upgrading it to HTTP/2, and THE Capture_Engine SHALL parse the connection as a Session.
8. WHERE an allow list is configured, WHEN a client sends a plaintext HTTP request to a host that matches no entry, THE MITM_Logger SHALL forward the request and relay the response without producing a Record.
9. WHEN the upstream server answers with status 101 a plaintext HTTP/1.1 request whose Upgrade header lists h2c (compared case-insensitively), THE Interceptor SHALL relay the remaining bytes unchanged, THE Capture_Engine SHALL parse them as HTTP/2, record the response on stream 1 as the response to the upgrade request, and produce a Session_Record of kind switch.
10. IF a client sends the HTTP/2 connection preface without TLS on a connection that the Host_Filter intercepts, THEN THE Interceptor SHALL connect to the target host, relay the bytes unchanged in both directions, and THE Capture_Engine SHALL parse the connection as HTTP/2.

### Requirement 14: HTTP exchange capture

**User Story:** As an ingest author, I want one record per HTTP exchange with the full request and response, so that I can reconstruct API calls.

#### Acceptance Criteria

1. WHEN an intercepted HTTP exchange that carries no SSE_Stream completes with both the request and the response fully received, THE Capture_Engine SHALL produce exactly one HTTP_Record containing the request method, the absolute request URL (scheme, host, any non-default port, path, and query string), the request protocol version ("HTTP/1.0", "HTTP/1.1", or "HTTP/2"), every request header name and value including repeated headers, the request body, every request Trailer in received order, the status code and header fields of every Interim_Response in received order, the response status code, every response header, the response body, and every response Trailer in received order. A message that carries no body SHALL have an empty body recorded.
2. WHERE Content_Decoding is enabled, WHEN the Capture_Engine decodes the complete body of an HTTP message whose Content-Encoding lists at least one Decodable_Coding and no coding other than a Decodable_Coding or identity, THE Capture_Engine SHALL store the body with every listed coding removed, label the removed codings in their listed order, and keep the Content-Encoding header value unchanged in the recorded headers.
3. IF an intercepted HTTP exchange fails before the response status code and headers are received because the client disconnects, the upstream connection fails, an HTTP/2 stream ends as in Requirement 6 criterion 10, or capture stops under Requirement 12 criterion 18, THEN THE Capture_Engine SHALL produce exactly one HTTP_Record containing the request method, URL, protocol version, headers, the request body bytes received before the failure, a marker that the request body is incomplete when it was, and a non-empty error description, and no response fields.
4. WHEN the Capture_Engine produces an HTTP_Record, THE Capture_Engine SHALL include the Record_Identifier, the Capture_Time as the time the Interceptor began receiving the request (for a Pushed_Exchange, the PUSH_PROMISE frame), and the elapsed milliseconds from the Capture_Time to receipt of the last response byte or to the failure.
5. IF a captured HTTP message's Content-Encoding lists any coding other than a Decodable_Coding or identity, or decoding the body fails, or the body is incomplete, THEN THE Capture_Engine SHALL store the body bytes exactly as received after removal of Message_Framing, with no partially decoded output and no removed-coding label.
6. IF an intercepted HTTP exchange that carries no SSE_Stream fails after the response status code and headers are received and before the response body is fully received, THEN THE Capture_Engine SHALL produce exactly one HTTP_Record containing the request fields of criterion 1, the response status code and headers, the response body bytes received before the failure, a marker that the response body is incomplete, and a non-empty error description.
7. WHERE Content_Decoding is disabled, THE Capture_Engine SHALL store every captured HTTP body as received after removal of Message_Framing, with no coding removed.
8. THE Capture_Engine SHALL state in every HTTP_Record, for the request body and for the response body separately, whether the stored body was decoded and, when it was, the codings removed in their listed order.
9. WHEN an HTTP/2 exchange is captured, THE Capture_Engine SHALL record each header block's fields in received order exactly as decoded from HPACK, including pseudo-header fields and each repeated field such as each separate cookie field, and SHALL derive the absolute URL from `:scheme`, `:authority`, and `:path`, using the Host header in place of `:authority` when it is absent.
10. WHEN the upstream server sends a PUSH_PROMISE frame, THE Capture_Engine SHALL produce the HTTP_Record (or the SSE_Records when the pushed response begins an SSE_Stream) for that Pushed_Exchange with the request fields taken from the PUSH_PROMISE header block, an empty request body, a pushed marker, the promised stream identifier, and the identifier of the stream that carried the PUSH_PROMISE.
11. WHEN the Capture_Engine produces an HTTP_Record or an SSE_Record of kind open from an HTTP/2 stream, THE Capture_Engine SHALL include the HTTP/2 stream identifier.
12. WHEN an RST_STREAM or GOAWAY frame ends an HTTP2_Stream that carries neither an SSE_Stream nor a WebSocket before its request and response are fully received, THE Capture_Engine SHALL record the exchange as a failure under criterion 3 or 6, keeping every byte received, with an error description naming the frame type, the error code, and which peer sent the frame.

### Requirement 15: WebSocket capture and integrity

**User Story:** As an ingest author, I want each WebSocket open, message, and close as its own record, exactly once and in wire order, so that a stateful decoder can replay a connection without gaps or duplicates.

#### Acceptance Criteria

1. WHEN the upstream server accepts an intercepted WebSocket upgrade request, whether on HTTP/1.1 or as an Extended_CONNECT stream with a 2xx response on HTTP/2, THE Capture_Engine SHALL produce one WS_Record of kind open containing the Connection_Identifier, the sequence number 0, the handshake URL, the handshake request headers (including pseudo-header fields on HTTP/2), and the Capture_Time, and SHALL produce no HTTP_Record for that exchange.
2. WHEN an intercepted WebSocket connection carries a complete Data_Message in either direction, THE Capture_Engine SHALL produce exactly one WS_Record of kind message containing the Connection_Identifier, the sequence number, the direction (client-to-server or server-to-client), the opcode (text or binary), the message bytes, whether those bytes were inflated from permessage-deflate, and the Capture_Time, including for a message with a zero-byte payload.
3. WHEN an intercepted WebSocket connection ends, by a close frame from either peer, by either peer closing or resetting the underlying connection, by END_STREAM in both directions or an RST_STREAM on HTTP/2, or by a read or write error, THE Capture_Engine SHALL produce exactly one WS_Record of kind close containing the Connection_Identifier, the sequence number, the Capture_Time, and the count of Data_Messages observed in both directions combined, with 0 when none were observed.
4. THE Capture_Engine SHALL exclude ping, pong, and close control frames from WS_Records of kind message and from the Data_Message count.
5. WHEN a client opens a new WebSocket connection, including a reconnection to a URL used by an earlier connection, THE Capture_Engine SHALL assign it a Connection_Identifier that differs from that of every other WebSocket connection and SSE_Stream captured, including those captured before a restart.
6. IF the upstream server rejects a WebSocket upgrade request or the upgrade fails before it completes, THEN THE Capture_Engine SHALL produce no WS_Record for that attempt.
7. WHEN both directions send Data_Messages concurrently, THE Capture_Engine SHALL produce exactly one WS_Record of kind message for each Data_Message.
8. THE Capture_Engine SHALL define the Capture_Time of a WS_Record as: for open, the time the Interceptor began receiving the handshake request; for message, the time it received the last frame of the Data_Message; for close, the time the connection ended or capture stopped.
9. THE Capture_Engine SHALL give the open WS_Record the sequence number 0, each later WS_Record of that connection a sequence number exactly one greater than the previous one in the order the Interceptor received the events, and the close WS_Record the highest sequence number.
10. THE Capture_Engine SHALL assign each WS_Record a Capture_Time no earlier than that of the connection's WS_Record with the next lower sequence number, including when the clock port returns an earlier time.
11. THE Capture_Engine SHALL assign ascending sequence numbers to the message WS_Records of each direction in the order the sending endpoint sent those Data_Messages.
12. IF a Data_Message is received after either endpoint has sent a close frame or dropped its transport, and before both directions have stopped, THEN THE Capture_Engine SHALL produce its WS_Record before the close WS_Record, with a lower sequence number.
13. IF one direction of a WebSocket has stopped and the other has not stopped within 5 seconds, THEN THE Capture_Engine SHALL produce the close WS_Record and no further WS_Record for that connection, and for a WebSocket carried over HTTP/1.1 THE Interceptor SHALL close both sides, while for a WebSocket carried by an HTTP2_Stream THE Interceptor SHALL continue the Byte_Exact_Relay.
14. IF the write of a Batch that holds WS_Records fails as specified in Requirement 21 criterion 4, THEN THE Capture_Engine SHALL NOT reuse the sequence numbers of those WS_Records and SHALL keep numbering later WS_Records from the next sequence number.
15. WHILE a WebSocket connection remains open, THE Spool_Writer SHALL place each open and message WS_Record in a Batch_File in the Ready_Area without waiting for the connection to end, within the bound of Requirement 23 criterion 9.

### Requirement 16: Server-Sent Events capture

**User Story:** As an ingest author, I want each SSE stream recorded as an open record, one record per event, and a close record, so that I can process long-lived event streams incrementally and rebuild the exact response body.

#### Acceptance Criteria

1. WHEN the Interceptor receives the response headers of an intercepted HTTP response that begins an SSE_Stream, THE Capture_Engine SHALL produce one SSE_Record of kind open containing the Connection_Identifier, the sequence number 0, the request method, the absolute request URL, the request protocol version, the request headers, the request body bytes received before the response headers with a marker when incomplete, every Interim_Response in received order, the response status code and headers, the Content-Encoding codings removed from the SSE_Body in their listed order (an empty list when none), and the Capture_Time.
2. THE Capture_Engine SHALL record each SSE_Stream only as SSE_Records and SHALL produce no HTTP_Record for its exchange.
3. IF an intercepted HTTP response has the text/event-stream media type and its Content-Encoding lists a coding other than a Decodable_Coding or identity, or lists any coding other than identity while Content_Decoding is disabled, THEN THE Capture_Engine SHALL record the exchange as an HTTP_Record instead of an SSE_Stream.
4. WHEN the SSE_Body completes an SSE_Event, THE Capture_Engine SHALL produce exactly one SSE_Record of kind event containing the Connection_Identifier, the sequence number, the bytes of that SSE_Event including its terminating blank line, and the Capture_Time.
5. WHEN an SSE_Stream ends because the upstream completes the response body, the client disconnects, or the upstream connection or a read fails, whichever the Interceptor observes first, THE Capture_Engine SHALL produce exactly one SSE_Record of kind close containing the Connection_Identifier, the sequence number, the Capture_Time, the count of event SSE_Records produced for the stream, the SSE_Body bytes after the last complete SSE_Event (empty when none), every response Trailer in received order, and the end reason (normal end, client disconnect, upstream error, decode error, or capture error), with a non-empty error description for every reason other than normal end and client disconnect.
6. IF decoding the Content-Encoding of an SSE_Stream's response body fails, THEN THE Capture_Engine SHALL treat the SSE_Body as ending at the last byte decoded before the failure, and the close SSE_Record SHALL have the end reason decode error and SHALL carry every response body byte, as received after removal of Message_Framing, from the first byte that could not be decoded through the last byte received.
7. IF an RST_STREAM or GOAWAY frame ends an HTTP2_Stream that carries an SSE_Stream, THEN THE Capture_Engine SHALL give the close SSE_Record the end reason client disconnect when the client sent the frame and upstream error when the upstream server sent it, with an error description naming the frame type and the error code.
8. THE Capture_Engine SHALL give the open SSE_Record the sequence number 0, each later SSE_Record of the stream a sequence number exactly one greater than the previous one in SSE_Body order, and the close SSE_Record the highest sequence number.
9. THE Capture_Engine SHALL define the Capture_Time of an SSE_Record as: for open, the time the Interceptor began receiving the request; for event, the time it received the response bytes whose decoding completed the SSE_Event, or the time the SSE_Body ended when the end completed it; for close, the time the stream ended or capture stopped.
10. THE Capture_Engine SHALL assign each SSE_Record a Capture_Time no earlier than that of the stream's SSE_Record with the next lower sequence number.
11. WHEN the Capture_Engine begins a new SSE_Stream, including a reconnection to a URL used by an earlier stream, THE Capture_Engine SHALL assign it a Connection_Identifier that differs from that of every other WebSocket connection and SSE_Stream captured, including those captured before a restart.
12. IF the write of a Batch that holds SSE_Records fails as specified in Requirement 21 criterion 4, THEN THE Capture_Engine SHALL NOT reuse the sequence numbers of those SSE_Records and SHALL keep numbering later SSE_Records from the next sequence number.
13. WHILE an SSE_Stream remains open, THE Spool_Writer SHALL place each open and event SSE_Record in a Batch_File in the Ready_Area without waiting for the stream to end, within the bound of Requirement 23 criterion 9.

### Requirement 17: Session records

**User Story:** As an ingest author, I want one record stream per intercepted connection that says what the client offered, what the server chose, and how the connection changed over time, so that every other record can be read in the context of the connection that carried it.

#### Acceptance Criteria

1. WHEN the Capture_Engine begins parsing a Session, THE Capture_Engine SHALL produce one Session_Record of kind open containing the Session_Identifier, the sequence number 0, the Capture_Time, the scheme, the target authority as received, the server name from the ClientHello (none when absent), the client's ALPN_Protocol list in received order (none when absent), the ALPN_Protocol the upstream server selected (none when absent), and the protocol parsed ("HTTP/1.x" or "HTTP/2").
2. WHEN the Capture_Engine parses an HTTP/2 SETTINGS frame that is not an acknowledgement, in either direction, THE Capture_Engine SHALL produce one Session_Record of kind settings containing the Session_Identifier, the sequence number, the Capture_Time, the direction, and every setting identifier and value in received order, including unrecognized identifiers.
3. WHEN the Capture_Engine parses an HTTP/2 GOAWAY frame, in either direction, THE Capture_Engine SHALL produce one Session_Record of kind goaway containing the Session_Identifier, the sequence number, the Capture_Time, the direction, the last stream identifier, the error code, and the additional debug data bytes.
4. WHEN the protocol of a Session changes, by an h2c upgrade or by an HTTP/1.1 WebSocket upgrade that the upstream server accepts, THE Capture_Engine SHALL produce one Session_Record of kind switch containing the Session_Identifier, the sequence number, the Capture_Time, the protocol before and after the change, and, for a WebSocket upgrade, the Connection_Identifier.
5. WHEN a Session ends, THE Capture_Engine SHALL produce exactly one Session_Record of kind close containing the Session_Identifier, the sequence number, the Capture_Time, and an end reason (client closed, upstream closed, error, capture stopped, or shutdown), with a non-empty error description for an error.
6. THE Capture_Engine SHALL include the Session_Identifier in every HTTP_Record, WS_Record, and SSE_Record captured from a Session.
7. THE Capture_Engine SHALL give the open Session_Record the sequence number 0, each later Session_Record of the Session a sequence number exactly one greater than the previous one, and each a Capture_Time no earlier than the previous one.
8. THE Spool_Writer SHALL batch, name, place, and finalize the Session_Records of each Session as it does the WS_Records of a WebSocket connection, using the Session_Identifier in place of the Connection_Identifier and the "session" Kind_Directory.
9. THE Capture_Engine SHALL produce no Session_Record for a connection that the Host_Filter tunnels or that ends under Requirement 12 criterion 11 before parsing begins.

### Requirement 18: Lossless payloads and large bodies

**User Story:** As an operator, I want the exact original bytes preserved in every record, and large and streamed bodies relayed as they arrive without unbounded memory use, so that no captured byte is lost and the proxy stays responsive.

#### Acceptance Criteria

1. THE Capture_Engine SHALL preserve in the Record the complete captured bytes of every HTTP request body, HTTP response body, WebSocket Data_Message, SSE_Event, and the trailing and undecoded bytes of every close SSE_Record, with no byte truncated or discarded whatever the payload's size, except a payload affected by a Spill_File failure under criterion 8.
2. THE captured bytes of an HTTP body SHALL be the bytes received after removal of Message_Framing and of any Content-Encoding decoded under Requirement 14 criterion 2, up to the failure for an incomplete body. THE captured bytes of a Data_Message SHALL be its payload after reassembly, unmasking, and inflation where permessage-deflate applies.
3. WHEN the Capture_Engine stores a captured payload that is valid UTF-8 as defined by RFC 3629, including a zero-length payload, THE Capture_Engine SHALL store it as a UTF-8 string with the payload encoding label "utf8", regardless of the declared Content-Type or WebSocket opcode.
4. WHEN the Capture_Engine stores a captured payload that is not valid UTF-8, THE Capture_Engine SHALL store it as base64 text (RFC 4648 section 4 alphabet, "=" padding, no line breaks) with the payload encoding label "base64", regardless of the declared Content-Type or WebSocket opcode.
5. THE MITM_Logger SHALL write every payload field so that decoding it according to its label yields a byte sequence identical in length and content to the captured bytes, with no truncation, no byte substitution, no replacement of invalid sequences with U+FFFD, no line-ending conversion, and no Unicode normalization, including for payloads containing U+0000, other control characters, or a byte order mark.
6. WHEN a WebSocket Data_Message consists entirely of one complete gzip stream (RFC 1952) or zlib stream (RFC 1950) that decompresses without error, leaves no trailing bytes, and produces at most 64 MiB, THE Capture_Engine SHALL include a decoded field holding the inflated bytes, encoded and labeled under criteria 3 and 4, with the removed format labeled "gzip" or "zlib", while keeping the original payload field unchanged. IF decompression fails, ends early, leaves trailing bytes, or exceeds 64 MiB, THEN THE Capture_Engine SHALL include no decoded field.
7. WHILE MITM_Logger holds a captured payload, THE MITM_Logger SHALL hold in memory at most the In_Memory_Payload_Limit of that payload's received bytes, at most the In_Memory_Payload_Limit of its decoded form, and at most the In_Memory_Payload_Limit of its serialized form while the Spool_Writer writes it, and SHALL keep the remaining bytes in Spill_Files in the Tmp_Area, each with a name unique within the Tmp_Area.
8. IF creating, writing, or reading back a Spill_File fails, THEN THE MITM_Logger SHALL continue relaying the affected connection without interruption, hold no more of that payload in memory than the In_Memory_Payload_Limit, and handle the Batch that receives the Record holding that payload as a failed write under Requirement 21 criterion 4, so that no Record with an incomplete copy reaches the Ready_Area.
9. WHEN the rename of a Batch_File into the Ready_Area completes, or the write of its Batch fails, THE MITM_Logger SHALL delete from the Tmp_Area every remaining Spill_File created for a Record in that Batch within 1 second and before exiting at a Graceful_Shutdown, including a Spill_File of decoded bytes that the Record omits.
10. THE Capture_Engine SHALL record every header field, header block, Trailer, and Interim_Response in full whatever its size, holding in memory at most the In_Memory_Payload_Limit of any one header block and keeping the rest in Spill_Files.

### Requirement 19: Sensitive header redaction

**User Story:** As an operator, I want credentials in headers masked on disk, so that spooled records are safer to store and share.

#### Acceptance Criteria

1. WHERE redaction is enabled, WHEN the Capture_Engine produces a Record, THE Redactor SHALL replace each value, including an empty value, of every header whose name is in the Redacted_Header_Names (matched case-insensitively), in the request headers, response headers, Interim_Response fields, and Trailers of each HTTP_Record and each open and close SSE_Record, and in the handshake request headers of each open WS_Record, with the Redaction_Marker, keeping each header name and the number of occurrences unchanged, before the Spool_Writer appends the Record to a Batch.
2. WHERE redaction is disabled, THE Spool_Writer SHALL write every header name and value exactly as captured.
3. WHERE redaction is enabled, THE Redactor SHALL leave every header not in the Redacted_Header_Names, every HTTP body, every WebSocket payload, and every SSE_Event unchanged.
4. THE Interceptor SHALL forward every header to its peer with the value as received, whether redaction is enabled or disabled.
5. THE MITM_Logger SHALL treat redaction as enabled unless the configuration explicitly disables it.
6. WHERE the configuration lists additional header names to redact, THE MITM_Logger SHALL add them to the default Redacted_Header_Names.
7. WHERE the configuration replaces the Redacted_Header_Names, THE MITM_Logger SHALL use exactly the configured list, without the defaults.
8. IF a configured header name is empty or contains a character not allowed in an HTTP field name, THEN THE MITM_Logger SHALL write an error naming the name and exit at startup with a non-zero status without accepting any connection.

### Requirement 20: Spool directory layout and identifiers

**User Story:** As an ingest author, I want a predictable, bounded, sortable directory layout grouped by host, record kind, and minute, so that I can scan one host and time range without listing the whole Spool and remove ingested records efficiently.

#### Acceptance Criteria

1. THE Spool_Writer SHALL create directly under the Spool path only the Tmp_Area named "tmp", the Ready_Area root named "ready", and the Journal_Directory named "journal".
2. THE MITM_Logger SHALL create every in-progress Batch_File and Spill_File directly in the Tmp_Area and SHALL create no subdirectory there.
3. THE Spool_Writer SHALL create in the Ready_Area root only Host_Directories, in each Host_Directory only Kind_Directories, in each Kind_Directory only day directories named YYYYMMDD, in each day directory only hour directories named HH (00 to 23), and in each hour directory only Time_Buckets named MM (00 to 59), all in UTC and zero-padded to full width.
4. THE Spool_Writer SHALL place Batch_Files only in Time_Buckets: HTTP_Records under "http", WS_Records under "ws", SSE_Records under "sse", and Session_Records under "session" of the Host_Directory of the Records' Normalized_Host, regardless of URL scheme.
5. THE Spool_Writer SHALL use one Host_Directory for every Batch_File whose Records have the same Normalized_Host, including Records of connections to different ports of that host, while the URLs recorded keep their port.
6. WHEN a Record's Normalized_Host is a Plain_DNS_Name, THE Spool_Writer SHALL use it byte for byte as the Host_Directory name.
7. WHEN a Record's Normalized_Host is not a Plain_DNS_Name, THE Spool_Writer SHALL use an underscore followed by the host with every byte outside `[a-z0-9.-]` escaped as an underscore and two lowercase hexadecimal digits, which is never a Plain_DNS_Name and is at most 255 bytes whenever the host is at most 64 bytes.
8. THE Spool_Writer SHALL form every Host_Directory name only from lowercase ASCII letters, digits, period, hyphen, and underscore, with a length of 1 to 255 bytes and a value other than "." and "..", and SHALL map each Normalized_Host to its name deterministically and injectively, so that no Normalized_Host causes a write outside the Ready_Area.
9. IF the encoded Host_Directory name of a Normalized_Host would exceed 255 bytes, THEN THE Spool_Writer SHALL create no directory for it and SHALL handle each Batch of its Records as a failed write under Requirement 21 criterion 4.
10. THE Spool_Writer SHALL name each Batch_File as its Batch_Identifier followed by ".yaml", or ".yaml.zst" where compression is enabled, using the same extension for every Batch_File of one run, only ASCII letters, digits, period, hyphen, and underscore, underscore only as the separator between Batch_Identifier components, and at most 255 bytes.
11. THE Spool_Writer SHALL give each Record a Record_Identifier and each Batch a Batch_Identifier that differs from every other one that MITM_Logger has written or attempted to write to the same Spool path, including when compared without regard to ASCII letter case, across all Host_Directories and Time_Buckets, concurrent connections, earlier runs, and Batch_Files that a Consumer has since removed.
12. THE Spool_Writer SHALL begin each Record_Identifier with the Record's Capture_Time and each Batch_Identifier with the Batch_Open_Time, each as a 26-character UTC timestamp `YYYYMMDDTHHMMSS.NNNNNNNNNZ` with zero-padded fields and nine digits of nanoseconds.
13. THE Spool_Writer SHALL form each HTTP_Record's Record_Identifier as the Capture_Time, an underscore, and an identifier unique to the exchange, and each HTTP Batch_Identifier as the Batch_Open_Time, an underscore, and an identifier unique to the Batch across all runs on the same Spool path.
14. THE Spool_Writer SHALL form each WS_Record's and SSE_Record's Record_Identifier from, in order and separated by underscores, the Record's Capture_Time, the Connection_Identifier, the sequence number zero-padded to 20 digits, and an event tag ("open", "c2s", "s2c", or "close" for a WS_Record; "open", "event", or "close" for an SSE_Record), and each Session_Record's Record_Identifier likewise with the Session_Identifier and the tag "open", "settings", "goaway", "switch", or "close".
15. THE Spool_Writer SHALL form the Batch_Identifier of each Batch of a WebSocket connection, SSE_Stream, or Session from, in order and separated by underscores, the Batch_Open_Time, the Connection_Identifier or Session_Identifier, and the sequence number of the Batch's first Element zero-padded to 20 digits.
16. THE MITM_Logger SHALL generate Session_Identifiers, Connection_Identifiers, exchange identifiers, and HTTP Batch_Identifier suffixes as a 128-bit random run identifier drawn once per process start, a hyphen, and a per-run 64-bit counter, using lowercase characters only.
17. THE Spool_Writer SHALL form each Record_Identifier only from ASCII letters, digits, period, hyphen, and underscore, so that splitting it at each underscore yields its components.
18. WHEN the Spool_Writer has selected the destination Time_Bucket for a Batch_File, THE Spool_Writer SHALL, before issuing the rename, create each missing directory on the destination path with owner read, write, and execute permission only, SHALL treat a directory that another write or a Consumer creates concurrently as already existing, and SHALL leave the permissions of existing directories unchanged.
19. WHEN MITM_Logger creates a Batch_File or Spill_File in the Tmp_Area, THE MITM_Logger SHALL create it with owner read and write permission only, and SHALL preserve the permissions through the move into the Ready_Area.

### Requirement 21: Atomic finalization and no ingest state

**User Story:** As an ingest author, I want to see only complete files in the ready area and to consume them without coordinating with the proxy, so that I never read a half-written file and the proxy never depends on my progress.

#### Acceptance Criteria

1. THE Spool_Writer SHALL write each Batch to its own new file in the Tmp_Area with a unique name, and SHALL create or modify no file in the Ready_Area for that Batch before the file is complete and closed.
2. WHEN a Batch has been finalized and all bytes of its Batch_File have been written to its Tmp_Area file and the file has been closed, THE Spool_Writer SHALL move the file into the Batch's Time_Bucket only by a same-filesystem no-replace rename and never by copying.
3. IF a file with the destination name already exists in the destination Time_Bucket, THEN THE Spool_Writer SHALL leave the existing file unchanged and handle the new Batch as a failed rename under criterion 4.
4. IF serializing, compressing, writing, closing, creating a directory for, or renaming a Batch_File fails, including a cross-device rename error and a rename whose retries are exhausted, THEN THE Spool_Writer SHALL leave no file for that Batch in the Ready_Area, delete that Batch's Tmp_Area file if one exists, write a log entry with the Batch_Identifier, the number of Elements, and the cause, place none of that Batch's Records in another Batch, and continue with later Batches without interrupting proxied connections.
5. IF a rename fails because a directory on the destination path is missing, including one that a Consumer removed, THEN THE Spool_Writer SHALL recreate the missing directories and retry, making at most 3 rename attempts in total for that Batch_File, counting attempts made before a change of Time_Bucket.
6. WHEN the Spool_Writer has moved a Batch_File into the Ready_Area, THE Spool_Writer SHALL perform no further write, append, truncate, rename, read, permission change, or delete on that file.
7. THE MITM_Logger SHALL NOT delete or rename any directory in the Ready_Area, including empty Time_Buckets, so that only the Consumer removes files and directories from the Ready_Area.
8. THE MITM_Logger SHALL write no file, log entry, or endpoint response stating whether a Consumer has read, moved, or deleted a Batch_File, and SHALL accept no acknowledgement of consumption.
9. THE MITM_Logger SHALL continue intercepting connections and writing Batch_Files whether or not a Consumer is running and regardless of how many Batch_Files the Ready_Area contains.
10. THE Spool_Writer SHALL write exactly one Element per Record in exactly one Batch_File, unless the Batch's write fails, and SHALL never write another Element with the same Record_Identifier or another Batch_File with the same Batch_Identifier, including after a Consumer deletes the original file and after a restart.
11. WHEN MITM_Logger starts, THE Spool_Writer SHALL, before accepting any proxy connection, create whichever of the Spool, Tmp_Area, Ready_Area root, and Journal_Directory is missing with owner read, write, and execute permission only, create no missing directory above the Spool path, and leave every existing file and directory unmodified except for the Tmp_Area cleanup of criterion 14.
12. WHEN MITM_Logger starts, THE Spool_Writer SHALL verify that the Tmp_Area and the Ready_Area root are on the same filesystem, and IF they are not, THEN THE MITM_Logger SHALL log the mismatched directories, write no Batch_File, and exit with a non-zero status without accepting any connection.
13. IF, during startup, any of the Spool, Tmp_Area, Ready_Area root, and Journal_Directory exists but is not a directory, or cannot be created, or the Spool_Writer cannot create and delete its startup check file in the Tmp_Area, THEN THE MITM_Logger SHALL log the path and the cause and exit with a non-zero status without accepting any connection.
14. IF the Tmp_Area contains files when MITM_Logger starts, THEN THE Spool_Writer SHALL NOT move any of them into the Ready_Area, SHALL delete, before accepting any connection, every one whose name has the form of an in-progress Batch_File, a compressed in-progress Batch_File, a Spill_File, or a startup check file, and SHALL leave every other file unchanged.
15. IF another running MITM_Logger process is using the same Spool path when MITM_Logger starts, THEN THE MITM_Logger SHALL log the Spool path and exit with a non-zero status without creating, modifying, or deleting any file in the Spool.
16. THE Spool_Writer SHALL create nothing in the Spool other than the Tmp_Area, the Ready_Area and its Host_Directories, Kind_Directories, day, hour, and Time_Bucket directories, in-progress Batch_Files and Spill_Files, finalized Batch_Files, the Journal_Directory, the Journal_File, Rotated_Journal_Files, a single advisory lock file for criterion 15, and the startup check file.
17. WHERE the Spool path is not configured, THE MITM_Logger SHALL run as a proxy and CA service and write no Records.

### Requirement 22: Time bucket finalization and sealing

**User Story:** As an ingest author, I want each minute's Time_Bucket to stop receiving files a few seconds after the minute ends, so that I can ingest and delete a whole Time_Bucket without racing MITM Logger.

#### Acceptance Criteria

1. WHEN the Spool_Writer moves a Batch_File into the Ready_Area, THE Spool_Writer SHALL place it in the Time_Bucket whose UTC minute contains the Finalize_Time that applies when the successful rename is issued, and the Batch_Open_Time and the Capture_Times of its Records SHALL have no effect on the choice, which SHALL NOT change the Batch_Identifier, file name, or content (for example Finalize_Times of 14:05:59.999999999, 14:06:00.000000000, and 00:00:00.000000000 on the next day select 14/05, 14/06, and 00/00 respectively).
2. WHEN the Spool_Writer is about to issue a directory-creation or rename call on a Batch_File's destination path, including each retry, THE Spool_Writer SHALL take one clock port reading after the Batch_File is closed, with no other clock or filesystem Port call for that Batch between that reading and the call, and SHALL use the Batch's first such reading, adjusted under criterion 3, as its Finalize_Time.
3. IF a clock reading is earlier than the latest Finalize_Time already taken for any Batch in the current run, THEN THE Spool_Writer SHALL use that latest Finalize_Time instead, so that Finalize_Times are non-decreasing within a run, and the first Finalize_Time of a run SHALL equal the clock reading unchanged.
4. IF a later clock reading for a Batch, as adjusted, is more than 1 second after the end of the UTC minute of the Time_Bucket currently selected for it, THEN THE Spool_Writer SHALL use that reading as the new Finalize_Time and send the pending call and every later call for that Batch to the Time_Bucket it selects, counting earlier rename attempts toward the limit in Requirement 21 criterion 5 and not counting the change as an attempt.
5. WHILE the Time_Bucket is a Sealed_Time_Bucket, the system clock has not returned a time earlier than a time it returned before since the end of that Time_Bucket's minute (including across restarts), and each directory-creation and rename call completes within 4 seconds of its clock reading, THE Spool_Writer SHALL place no Batch_File in that Time_Bucket and SHALL NOT create or recreate its directory, including after a Consumer removed it.
6. WHILE the clock and call-completion conditions of criterion 5 hold, THE Spool_Writer SHALL NOT create or recreate an hour directory later than the Seal_Grace_Period after the end of its UTC hour, nor a day directory later than the Seal_Grace_Period after the end of its UTC day.

### Requirement 23: Record batching

**User Story:** As an operator, I want records grouped into batch files that close at a record limit or an age limit, whichever comes first, so that the spool uses few inodes while each record still reaches the ready area within a bounded time.

#### Acceptance Criteria

1. THE Spool_Writer SHALL append each Record, as one Element, to the open Batch of its Batch_Key in the order the Capture_Engine produced the Records, and SHALL open a new Batch when the Batch_Key has none, so that each Batch_Key has at most one open Batch.
2. WHEN the number of Elements in an open Batch reaches the Batch_Record_Limit, THE Spool_Writer SHALL finalize the Batch.
3. WHEN the Batch_Age_Limit has elapsed since the first Element was appended to an open Batch, THE Spool_Writer SHALL finalize it even when no further Element arrives, measuring the time through the clock port as elapsed time that system clock changes do not affect.
4. WHEN the close Record of a WebSocket connection, SSE_Stream, or Session has been appended to its Batch, THE Spool_Writer SHALL finalize that Batch.
5. WHEN a Graceful_Shutdown begins, THE Spool_Writer SHALL append every Record already produced or produced during shutdown, finalize every open Batch, and complete the rename of every finalized Batch_File into the Ready_Area, or fail that Batch under Requirement 21 criterion 4, before MITM_Logger exits.
6. THE Spool_Writer SHALL finalize each Batch at the first occurrence of any of criteria 2 to 5 and 8, SHALL NOT finalize it earlier, and SHALL append no Element after finalizing it.
7. THE Spool_Writer SHALL complete the rename of each Batch_File of a Batch_Key, or fail it, before issuing the rename of the next Batch_File of that Batch_Key, and SHALL NOT take the first clock reading of Requirement 22 criterion 2 for that next Batch_File until then, so that the Time_Buckets of one Batch_Key's Batch_Files are non-decreasing in the order the Batches were opened.
8. WHERE batching is disabled, WHEN the first Element is appended to a Batch, THE Spool_Writer SHALL finalize that Batch before appending another Element, so that each Batch_File holds exactly one Element.
9. WHILE the filesystem Port calls for a Batch_File take at most 500 milliseconds in total and its uncompressed content is at most 1 MiB, THE Spool_Writer SHALL place each Element in the Ready_Area no later than 1 second after the later of: the moment the Batch_Age_Limit has elapsed since the Capture_Engine produced the Element's Record, and the moment the same Batch_Key's previous Batch finished its rename or failed.
10. THE Spool_Writer SHALL name and place the Batch_Files of each WebSocket connection, SSE_Stream, and Session so that walking its Time_Buckets in ascending byte-wise path order, sorting file names byte-wise within each, and reading each file's Elements in list order lists its Records in ascending sequence number order.
11. THE MITM_Logger SHALL treat batching as enabled unless the configuration explicitly disables it.
12. IF a configured Batch_Record_Limit is not a whole number from 1 to 1,000,000, or a configured Batch_Age_Limit is not a whole number of seconds from 1 to 3,600, including where batching is disabled, THEN THE MITM_Logger SHALL log the invalid value and exit at startup with a non-zero status without accepting any connection.

### Requirement 24: YAML Batch_File format

**User Story:** As an ingest author, I want every spool file to be one YAML list of records that any YAML parser reads the same way, so that I can parse batches with standard tools and recover the exact captured bytes.

#### Acceptance Criteria

1. THE Spool_Writer SHALL write the uncompressed content of each Batch_File as exactly one YAML document, encoded in UTF-8 without a byte order mark, with no directives, tags, anchors, or aliases, whose root node is a sequence holding one Element per Record in the order appended.
2. THE Spool_Writer SHALL write each Element as a YAML mapping containing a kind value, the Record_Identifier, the Capture_Time, and a schema version integer of at least 1, where the kind is one of twelve distinct fixed strings: HTTP exchange, WebSocket open, WebSocket message, WebSocket close, SSE open, SSE event, SSE close, Session open, Session settings, Session goaway, Session switch, and Session close.
3. THE Spool_Writer SHALL write every string value, including header names and values, URLs, identifiers, timestamps, error descriptions, and payloads, as a YAML double-quoted scalar.
4. THE Spool_Writer SHALL write each character of a double-quoted scalar in order, as an escape sequence when it is the double quote, the backslash, any of U+0000 to U+001F, any of U+007F to U+009F, U+2028, U+2029, U+FEFF, U+FFFE, or U+FFFF, and literally otherwise, using only the escapes `\"`, `\\`, `\0`, `\a`, `\b`, `\t`, `\n`, `\v`, `\f`, `\r`, `\e`, `\N`, `\L`, `\P`, `\x` with 2 hexadecimal digits, or `\u` with 4 hexadecimal digits.
5. THE Spool_Writer SHALL write every mapping key with a length of 1 to 64 characters, unique within its mapping, either as a double-quoted scalar or as a plain scalar of lowercase letters, digits, and underscores that begins with a lowercase letter and is not `y`, `n`, `yes`, `no`, `on`, `off`, `true`, `false`, or `null`, and SHALL write every non-string scalar only as a plain decimal integer from 0 to 9,007,199,254,740,991 with no sign or leading zero (except 0) or as the plain scalar `true` or `false`.
6. THE Spool_Writer SHALL write each payload string in pieces without holding the whole serialized payload in memory beyond the In_Memory_Payload_Limit.
7. FOR ALL Records, writing the Record as an Element and parsing the Batch_File with a YAML 1.2 core schema parser SHALL succeed and yield values that equal the Record's captured values after decoding each payload per its label, with header values replaced only as Requirement 19 specifies (round-trip property).
8. FOR ALL Batch_Files, a YAML 1.1 parser with all implicit types and a YAML 1.2 core schema parser SHALL both parse the content without error and yield the same nesting, item order, and keys, and each scalar SHALL resolve in both to the same type (string, integer, or boolean) and value.

### Requirement 25: Batch_File compression

**User Story:** As an operator, I want to optionally compress batch files with zstd, so that disk use stays low, especially with larger batches.

#### Acceptance Criteria

1. WHERE compression is enabled, THE Spool_Writer SHALL write each Batch_File as exactly one complete Zstandard frame (RFC 8878), not a skippable frame, with no dictionary, a window size of at most 8 MiB, and no bytes before or after the frame.
2. WHERE compression is enabled, THE Spool_Writer SHALL finish and close the complete frame in the Tmp_Area before issuing the rename, and SHALL name the file with the ".yaml.zst" extension.
3. WHERE compression is disabled, THE Spool_Writer SHALL write the uncompressed YAML document and name the file with the ".yaml" extension.
4. THE MITM_Logger SHALL treat compression as disabled unless the configuration explicitly enables it.
5. FOR ALL Batches, decompressing the compressed Batch_File with a conforming RFC 8878 decoder SHALL yield exactly the bytes of the uncompressed document for the same Batch (round-trip property).
6. IF compressing a Batch fails, THEN THE Spool_Writer SHALL handle it as a failed write under Requirement 21 criterion 4 and SHALL NOT write that Batch uncompressed or with the ".yaml" extension.

### Requirement 26: Finalize journal

**User Story:** As an ingest author, I want a tail-able file that lists every Batch_File as it lands in the ready area, so that my ingester can follow and resume from a file offset without scanning the filesystem.

#### Acceptance Criteria

1. WHEN MITM_Logger starts, THE Spool_Writer SHALL, before accepting any connection, create the Journal_Directory if missing with owner-only permission and open the Journal_File for appending, creating it with owner read and write permission only if missing, and IF either fails, THEN THE MITM_Logger SHALL log the path and cause and exit with a non-zero status.
2. WHEN the rename of a Batch_File into the Ready_Area completes, THE Spool_Writer SHALL append its Journal_Line to the Journal_File with a single append of the complete line, only after the rename completed, in the order the renames completed, and SHALL append no Journal_Line for a Batch whose write failed.
3. THE Spool_Writer SHALL write only Journal_Lines to the Journal_File and SHALL record nothing in the Journal_Directory about whether a Consumer has read, moved, or deleted a Batch_File.
4. WHERE built-in journal rotation is enabled, WHEN the Journal_File has reached 64 MiB or one hour has elapsed through the clock Port since it was opened, whichever occurs first, THE Spool_Writer SHALL rename it to a Rotated_Journal_File and create a new empty Journal_File before appending the next Journal_Line.
5. THE Spool_Writer SHALL never split a Journal_Line between files and SHALL never overwrite, truncate, or delete a Rotated_Journal_File.
6. THE MITM_Logger SHALL treat built-in journal rotation as enabled unless the configuration disables it with the no-journal-rotate option.
7. WHEN MITM_Logger receives SIGHUP, THE Spool_Writer SHALL close the Journal_File, reopen the path for appending (creating it with owner read and write permission only if missing), and append later Journal_Lines to the reopened file.
8. WHEN MITM_Logger receives SIGUSR1 and built-in rotation is enabled, THE Spool_Writer SHALL rotate the Journal_File before appending the next Journal_Line, and WHEN rotation is disabled, THE MITM_Logger SHALL log that the signal was ignored and leave the Journal_File unchanged.
9. WHILE MITM_Logger handles SIGHUP or SIGUSR1, THE MITM_Logger SHALL continue relaying connections, capturing Records, and writing Batch_Files.
10. IF appending a Journal_Line, rotating, or reopening the Journal_File fails, THEN THE MITM_Logger SHALL log the path and cause, continue relaying and writing Batch_Files, and try to reopen the Journal_File before the next append.
11. IF MITM_Logger terminates abruptly without a power loss, THEN THE Journal_File SHALL contain only complete Journal_Lines except at most one final line without a terminating LF, and a Batch_File renamed before termination may lack a Journal_Line.
12. WHEN MITM_Logger starts, THE MITM_Logger SHALL NOT scan the Ready_Area to add Journal_Lines for Batch_Files that lack them.

### Requirement 27: Durability on abrupt termination and power loss

**User Story:** As an operator, I want an unexpected shutdown or a power loss to leave a clean spool and a journal I can trust, so that a consumer never trips over corrupt or partial records.

#### Acceptance Criteria

1. IF the MITM_Logger process terminates abruptly while the host operating system keeps running, THEN every non-directory file in the Ready_Area SHALL be a complete Batch_File that, after zstd decompression when its name ends in ".yaml.zst", parses as exactly one YAML document per Requirement 24 with no missing or trailing bytes.
2. IF the process terminates abruptly while a Batch is open or before the rename of its file completed, THEN the partially written file SHALL exist only in the Tmp_Area, and no file named with that Batch_Identifier and no Element of that Batch SHALL exist in the Ready_Area.
3. IF the process terminates abruptly, THEN every Batch_File whose rename completed before termination SHALL remain in the Ready_Area byte for byte identical to its content at the rename, unless a Consumer removed it.
4. IF the process terminates abruptly while a WebSocket connection, SSE_Stream, or Session is open, THEN for every Record present with a sequence number n greater than 0, the Record of the same connection with sequence number n − 1 SHALL also be present in the same or an earlier Batch_File, unless a Consumer removed it or its Batch failed to write before termination.
5. WHEN all bytes of a Batch_File have been written in the Tmp_Area, THE Spool_Writer SHALL flush the file's contents to stable storage before issuing its rename, using a full-sync operation on platforms where a plain flush does not reach the storage device.
6. WHEN the rename of a Batch_File completes, THE Spool_Writer SHALL flush the Time_Bucket directory, every directory it created on that path, and the parent of the highest directory it created, to stable storage before appending the Journal_Line.
7. WHEN the Spool_Writer appends a Journal_Line, THE Spool_Writer SHALL flush the Journal_File to stable storage before appending the next one, and SHALL flush the Journal_Directory after every rotation and after creating a new Journal_File.
8. IF the host loses power or the operating system crashes, THEN every complete Journal_Line flushed before the failure SHALL name a Batch_File that is present and complete in the Ready_Area after restart, unless a Consumer removed it.
9. WHEN MITM_Logger starts after a power loss or crash, THE MITM_Logger SHALL perform no recovery beyond the Tmp_Area cleanup of Requirement 21 criterion 14 and SHALL NOT scan the Ready_Area.

### Requirement 28: Configuration, command line, and signals

**User Story:** As an operator, I want the proxy configured from a file and command-line flags with clear failures at startup, so that a bad setting never produces a half-working proxy.

#### Acceptance Criteria

1. THE MITM_Logger SHALL read settings from a Config_File and from command-line flags, with a flag overriding the same setting in the Config_File, and SHALL document the default for every setting.
2. THE Config_File SHALL support at least: the listen address, the certificate retrieval path, the CA path, the Spool path, the host allow list, the upstream CA file, the redaction switch and header lists, the Content_Decoding switch, the batching switch, Batch_Record_Limit and Batch_Age_Limit, the compression switch, the journal rotation switch, the parser memory limits, and the certificate cache size.
3. IF any setting is invalid, THEN THE MITM_Logger SHALL write an error naming the setting and the value, exit with a non-zero status, and accept no connection.
4. WHEN MITM_Logger receives SIGINT or SIGTERM, THE MITM_Logger SHALL begin a Graceful_Shutdown: stop accepting connections, end captured Sessions with end reason shutdown, finalize all Batches as in Requirement 23 criterion 5, and exit with status zero.
5. THE MITM_Logger SHALL write structured log entries with a level, a timestamp, and named fields, and SHALL NOT write the value of any header in the Redacted_Header_Names, any CA private key material, or any captured payload to the log.
6. WHEN the user runs `mitm-logger --help` or `mitm-logger <subcommand> --help`, THE MITM_Logger SHALL print usage for every flag and subcommand and exit with status zero.

### Requirement 29: Verification of the protocol handlers and the system

**User Story:** As a maintainer, I want strong automated checks on the self-built parsers and the end-to-end relay, so that I can trust them without third-party libraries behind them.

#### Acceptance Criteria

1. THE Workspace SHALL include property-based tests for each Wire_Crate and the SSE splitter that check chunking independence: for all valid inputs, any split of the input into slices yields the same events as one slice.
2. THE Workspace SHALL include a fuzz target for each Wire_Crate parser, the HPACK decoder, and the SSE splitter, and CI SHALL run each target for at least 60 seconds without a panic, hang, or out-of-memory failure.
3. THE Workspace SHALL include conformance tests for HPACK using the public `hpack-test-case` vectors, for the HTTP/2 Passive_Parser using `h2spec`-style frame sequences, and for the WebSocket Passive_Parser using Autobahn test suite cases.
4. THE Workspace SHALL include an integration test that sends HTTP/1.0, HTTP/1.1, HTTP/2 (several concurrent streams), WebSocket, and SSE traffic through the Interceptor to a local test server, and checks that each peer receives exactly the bytes the other sent.
5. THE Workspace SHALL include an integration test that a client trusting the CA completes a TLS handshake for an intercepted host without a certificate error, and that the client sees the upstream's own certificate for a tunneled host.
6. THE Workspace SHALL include a test that parses every produced Batch_File with an independent YAML 1.1 parser and an independent YAML 1.2 parser, and compares the decoded payloads to the bytes sent.
7. THE Workspace SHALL include crash tests that kill the process at points before and after each rename and verify the invariants of Requirement 27 criteria 1 to 4.
8. THE Workspace SHALL include a test that uses in-memory Port doubles to run the Domain_Core with no socket, file, or system clock access.

### Requirement 30: Roadmap

**User Story:** As a maintainer, I want an ordered set of milestones, so that each step delivers working behavior and de-risks the next.

#### Acceptance Criteria

1. THE project SHALL deliver Milestone 0 first: the Workspace, the dependency policy with `cargo-deny`, the CI commands of Requirement 1 criterion 10, the Port definitions, and empty crates that build (Requirements 1 and 2).
2. THE project SHALL deliver Milestone 1 second: CA_Provider persistence, `ca export`, `ca fingerprint`, the certificate retrieval endpoint, Leaf_Certificate issuance, and the Config_File and command line (Requirements 9, 10, 11, and 28).
3. THE project SHALL deliver Milestone 2 third: the Host_Filter, Tunnel, TLS interception, protocol mirroring, upstream verification, and Byte_Exact_Relay with no parsers attached (Requirements 12 and 13).
4. THE project SHALL deliver Milestone 3 fourth: the Passive_Parser contract, the HTTP/1.x Passive_Parser, and HTTP_Records for HTTP/1.0 and HTTP/1.1 with payload encoding, Content_Decoding, and redaction (Requirements 3, 4, 14, 18, and 19).
5. THE project SHALL deliver Milestone 4 fifth: the Spool_Writer with layout, atomic finalization, batching, the YAML format, compression, the journal, and durability, so that Milestone 3 Records reach the Ready_Area (Requirements 20 to 27).
6. THE project SHALL deliver Milestone 5 sixth: the WebSocket Passive_Parser over HTTP/1.1 upgrades including permessage-deflate, WS_Records, the SSE splitter, SSE_Records, and Session_Records (Requirements 7, 8, 15, 16, and 17).
7. THE project SHALL deliver Milestone 6 seventh: the HPACK decoder and HTTP/2 framing for HTTP_Records and Session_Records (Requirement 5).
8. THE project SHALL deliver Milestone 7 eighth: HTTP/2 multiplexing, Pushed_Exchanges, h2c, and WebSocket and SSE over HTTP/2 (Requirement 6 and the HTTP/2 criteria of Requirements 13 to 17).
9. THE project SHALL deliver Milestone 8 last: the full fuzzing, conformance, crash, and soak suites (Requirement 29), with each earlier Milestone adding its own property tests when it lands.
10. WHEN a Milestone is complete, THE project SHALL have a passing CI run of every command in Requirement 1 criterion 10 and every test written for that Milestone.
