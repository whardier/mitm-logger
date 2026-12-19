# Requirements Document

## Introduction

This spec delivers HTTP/2: the HPACK decoder, frame parsing, multiplexed stream tracking, pushed exchanges, cleartext HTTP/2, and the HTTP/2 forms of exchange, WebSocket, SSE, and session capture.

This spec builds on the http-capture and ws-sse specs.

The system overview and the order of the specs are in `.kiro/steering/project/overview.md`. A cross-reference to another spec names it, as in "Requirement 2 criterion 4 of the spool spec", where the spec named X is `.kiro/specs/mitm-logger-X`.

## Glossary

Every term written with capitals and underscores, such as Passive_Parser or Batch_File, is defined once for all specs of this project in `.kiro/steering/project/glossary.md`. This spec introduces no term outside that glossary.

## Requirements

### Requirement 1: HPACK and HTTP/2 framing

**User Story:** As an ingest author, I want HTTP/2 frames and header blocks decoded faithfully, so that I can see exactly what each peer sent.

#### Acceptance Criteria

1. WHEN the HTTP/2 Passive_Parser receives the 24-byte client connection preface `PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n`, THE Passive_Parser SHALL accept it and begin frame parsing, and IF the preface is absent or wrong, THEN THE Passive_Parser SHALL emit an error event and enter its terminal state.
2. THE HTTP/2 Passive_Parser SHALL decode every frame type defined in RFC 9113 (DATA, HEADERS, PRIORITY, RST_STREAM, SETTINGS, PUSH_PROMISE, PING, GOAWAY, WINDOW_UPDATE, CONTINUATION) and SHALL emit each unknown frame type as an opaque frame event.
3. THE HTTP/2 Passive_Parser SHALL remove padding and priority fields from frames and SHALL emit the remaining payload.
4. THE HPACK decoder SHALL decode header blocks per RFC 7541, including the static table, the dynamic table with size updates, and Huffman-coded strings, and SHALL emit header fields as ordered pairs of byte sequences without merging, splitting, or reordering them.
5. THE HTTP/2 Passive_Parser SHALL keep one HPACK decoder per direction of each connection, SHALL feed it header blocks in the order received on the wire, and SHALL join CONTINUATION frames to their HEADERS or PUSH_PROMISE frame before decoding.
6. IF an HPACK header block cannot be decoded, THEN THE HTTP/2 Passive_Parser SHALL emit an error event identifying the stream and enter its terminal state, because later header blocks cannot be decoded without the lost table state.
7. THE HPACK decoder SHALL size its dynamic table only from the SETTINGS_HEADER_TABLE_SIZE values and the dynamic table size updates observed on the connection, and SHALL impose no other limit on the dynamic table, a header block, or a decoded string.
8. THE HTTP/2 Passive_Parser SHALL accept the unencrypted cleartext form of HTTP/2 (prior knowledge and the h2c upgrade) with the same frame parsing as the TLS form.
9. FOR ALL header lists, encoding with a test-only HPACK encoder and then decoding SHALL return the original list (round trip).

### Requirement 2: HTTP/2 multiplexing and stream tracking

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
10. WHEN an RST_STREAM frame ends a stream, or a GOAWAY frame leaves a stream unprocessed, THE HTTP/2 Passive_Parser SHALL emit a stream-failure event naming the frame type, the error code, and which peer sent the frame. A GOAWAY frame leaves a stream unprocessed only when that stream was initiated by the peer that receives the GOAWAY frame and its identifier is higher than the frame's last stream identifier, so that a GOAWAY frame sent by the client affects only server-initiated (pushed) streams and never a client-initiated stream, whatever its last stream identifier. THE HTTP/2 Passive_Parser SHALL continue to track every other stream until it ends.

### Requirement 3: HTTP/2 capture attachment and cleartext HTTP/2

**User Story:** As an ingest author, I want capture attached to every intercepted HTTP/2 connection, with or without TLS, so that HTTP/2 traffic is recorded however the client reached it.

#### Acceptance Criteria

1. WHEN the upstream server selects "h2", THE Capture_Engine SHALL parse the Intercepted_TLS_Connection as HTTP/2.
2. WHEN the upstream server answers with status 101 a plaintext HTTP/1.1 request whose Upgrade header lists h2c (compared case-insensitively), THE Interceptor SHALL relay the remaining bytes unchanged, THE Capture_Engine SHALL parse them as HTTP/2, record the response on stream 1 as the response to the upgrade request, and produce a Session_Record of kind switch.
3. IF a client sends the HTTP/2 connection preface without TLS on a connection that the Host_Filter intercepts, THEN THE Interceptor SHALL connect to the target host, relay the bytes unchanged in both directions, and THE Capture_Engine SHALL parse the connection as HTTP/2.

### Requirement 4: HTTP/2 exchange, WebSocket, and SSE capture

**User Story:** As an ingest author, I want HTTP/2 streams recorded with the same record kinds as HTTP/1.x, so that I can process both protocols the same way.

#### Acceptance Criteria

1. THE Capture_Engine SHALL capture the exchange of each HTTP2_Stream under Requirement 3 of the http-capture spec, each WebSocket carried by an Extended_CONNECT stream under Requirement 3 of the ws-sse spec, and each SSE_Stream carried by an HTTP2_Stream under Requirement 4 of the ws-sse spec, with the additions of this requirement.
2. WHEN an HTTP/2 exchange is captured, THE Capture_Engine SHALL record each header block's fields in received order exactly as decoded from HPACK, including pseudo-header fields and each repeated field such as each separate cookie field, and SHALL derive the absolute URL from `:scheme`, `:authority`, and `:path`, using the Host header in place of `:authority` when it is absent.
3. WHEN the upstream server sends a PUSH_PROMISE frame, THE Capture_Engine SHALL produce the HTTP_Record (or the SSE_Records when the pushed response begins an SSE_Stream) for that Pushed_Exchange with the request fields taken from the PUSH_PROMISE header block, an empty request body, a pushed marker, the promised stream identifier, and the identifier of the stream that carried the PUSH_PROMISE.
4. WHEN the Capture_Engine produces an HTTP_Record or an SSE_Record of kind open from an HTTP/2 stream, THE Capture_Engine SHALL include the HTTP/2 stream identifier.
5. WHEN an RST_STREAM or GOAWAY frame ends an HTTP2_Stream, as Requirement 2 criterion 10 defines, that carries neither an SSE_Stream nor a WebSocket before its request and response are fully received, THE Capture_Engine SHALL record the exchange as a failure under Requirement 3 criteria 3 or 6 of the http-capture spec, keeping every byte received, with an error description naming the frame type, the error code, and which peer sent the frame.
6. IF an RST_STREAM or GOAWAY frame ends an HTTP2_Stream, as Requirement 2 criterion 10 defines, that carries an SSE_Stream, THEN THE Capture_Engine SHALL give the close SSE_Record the end reason client disconnect when the client sent the frame and upstream error when the upstream server sent it, with an error description naming the frame type and the error code.

### Requirement 5: HTTP/2 session records

**User Story:** As an ingest author, I want the HTTP/2 connection-level settings and shutdown frames in the session record stream, so that I can read each stream in the context of its connection.

#### Acceptance Criteria

1. WHEN the Capture_Engine parses an HTTP/2 SETTINGS frame that is not an acknowledgement, in either direction, THE Capture_Engine SHALL produce one Session_Record of kind settings containing the Session_Identifier, the sequence number, the Capture_Time, the direction, and every setting identifier and value in received order, including unrecognized identifiers.
2. WHEN the Capture_Engine parses an HTTP/2 GOAWAY frame, in either direction, THE Capture_Engine SHALL produce one Session_Record of kind goaway containing the Session_Identifier, the sequence number, the Capture_Time, the direction, the last stream identifier, the error code, and the additional debug data bytes.

### Requirement 6: Verification

**User Story:** As a maintainer, I want strong automated checks on the self-built HPACK decoder and HTTP/2 parser, so that I can trust them without third-party libraries behind them.

#### Acceptance Criteria

1. THE Workspace SHALL include property-based tests for the HTTP/2 Passive_Parser and the HPACK decoder that check chunking independence: for all valid inputs, any split of the input into slices yields the same events as one slice.
2. THE Workspace SHALL include a fuzz target for the HTTP/2 Passive_Parser and one for the HPACK decoder, and CI SHALL run each for at least 60 seconds without a panic, hang, or out-of-memory failure.
3. THE Workspace SHALL include conformance tests for HPACK using the public `hpack-test-case` vectors, and for the HTTP/2 Passive_Parser using `h2spec`-style frame sequences.
4. THE Workspace SHALL include an integration test that sends several concurrent HTTP/2 streams, a WebSocket over HTTP/2, and an SSE_Stream over HTTP/2 through MITM_Logger to a local test server, and checks that each peer receives exactly the bytes the other sent and that the Records hold exactly what was sent.
5. WHEN this spec is complete, THE Workspace SHALL have a passing CI run of every command in Requirement 1 criterion 10 of the foundation spec and of every test this spec adds.
