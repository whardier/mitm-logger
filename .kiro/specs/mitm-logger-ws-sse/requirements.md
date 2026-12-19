# Requirements Document

## Introduction

This spec delivers WebSocket and Server-Sent Events capture over HTTP/1.1: the WebSocket frame parser with permessage-deflate, the SSE splitter, and the per-message and per-event records with their ordering and integrity rules. The same parsers and records are reused over HTTP/2 by the http2 spec.

This spec builds on the http-capture spec.

The system overview and the order of the specs are in `.kiro/steering/project/overview.md`. A cross-reference to another spec names it, as in "Requirement 2 criterion 4 of the spool spec", where the spec named X is `.kiro/specs/mitm-logger-X`.

## Glossary

Every term written with capitals and underscores, such as Passive_Parser or Batch_File, is defined once for all specs of this project in `.kiro/steering/project/glossary.md`. This spec introduces no term outside that glossary.

## Requirements

### Requirement 1: WebSocket parsing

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

### Requirement 2: Server-Sent Events splitting

**User Story:** As an ingest author, I want an SSE stream split into events exactly, so that I can rebuild the response body and process events incrementally.

#### Acceptance Criteria

1. THE SSE splitter SHALL be a synchronous state machine with the Passive_Parser properties of Requirement 1 of the wire-http1 spec.
2. THE SSE splitter SHALL find SSE_Event boundaries from the SSE_Body byte sequence alone, so that the bytes and number of events do not depend on how the SSE_Body is split across network reads, chunks, or decoder outputs.
3. THE SSE splitter SHALL treat an SSE_Event as complete when its terminating blank line is an LF or a CRLF, a CR followed by an SSE_Body byte other than LF (that byte begins the next SSE_Event), or a CR that is the last byte of the SSE_Body.
4. WHEN a CR is the last byte of one read and an LF is the first byte of the next, THE SSE splitter SHALL treat them as one CRLF line ending within the same SSE_Event.
5. FOR ALL SSE_Bodies, concatenating the emitted SSE_Event bytes in order, followed by the trailing bytes emitted at the end of the SSE_Body, SHALL reproduce the SSE_Body byte for byte, however the SSE_Body was split across reads (round-trip property).

### Requirement 3: WebSocket capture and integrity

**User Story:** As an ingest author, I want each WebSocket open, message, and close as its own record, exactly once and in wire order, so that a stateful decoder can replay a connection without gaps or duplicates.

#### Acceptance Criteria

1. WHEN the upstream server accepts an intercepted WebSocket upgrade request, whether on HTTP/1.1 or as an Extended_CONNECT stream with a 2xx response on HTTP/2, THE Capture_Engine SHALL produce one WS_Record of kind open containing the Connection_Identifier, the Exchange_Number, the sequence number 0, the handshake URL, the handshake request headers (including pseudo-header fields on HTTP/2), the handshake response status code and response headers, and the Capture_Time, and SHALL produce no HTTP_Record for that exchange.
2. WHEN an intercepted WebSocket connection carries a complete Data_Message in either direction, THE Capture_Engine SHALL produce exactly one WS_Record of kind message containing the Connection_Identifier, the sequence number, the direction (client-to-server or server-to-client), the opcode (text or binary), the message bytes, whether those bytes were inflated from permessage-deflate, whether inflation failed (with a non-empty error description when it did), and the Capture_Time, including for a message with a zero-byte payload.
3. WHEN an intercepted WebSocket connection ends, by a close frame from either peer, by either peer closing or resetting the underlying connection, by END_STREAM in both directions or an RST_STREAM on HTTP/2, or by a read or write error, THE Capture_Engine SHALL produce exactly one WS_Record of kind close containing the Connection_Identifier, the sequence number, the Capture_Time, the count of Data_Messages observed in both directions combined (0 when none were observed), the status code and reason bytes of each close frame observed together with the peer that sent it (none when no close frame was observed), and an end reason (close frame, client closed, upstream closed, stream reset, half-closed timeout, error, capture stopped, or shutdown) with a non-empty error description for an error.
4. THE Capture_Engine SHALL exclude ping, pong, and close control frames from WS_Records of kind message and from the Data_Message count.
5. WHEN a client opens a new WebSocket connection, including a reconnection to a URL used by an earlier connection, THE Capture_Engine SHALL assign it a Connection_Identifier that differs from that of every other WebSocket connection and SSE_Stream captured, including those captured before a restart.
6. IF the upstream server rejects a WebSocket upgrade request or the upgrade fails before it completes, THEN THE Capture_Engine SHALL produce no WS_Record for that attempt.
7. WHEN both directions send Data_Messages concurrently, THE Capture_Engine SHALL produce exactly one WS_Record of kind message for each Data_Message.
8. THE Capture_Engine SHALL define the Capture_Time of a WS_Record as: for open, the time the Interceptor began receiving the handshake request; for message, the time it received the last frame of the Data_Message; for close, the time the connection ended or capture stopped.
9. THE Capture_Engine SHALL give the open WS_Record the sequence number 0, each later WS_Record of that connection a sequence number exactly one greater than the previous one in the order the Capture_Engine processes the events, which criterion 11 fixes within each direction and Requirement 3 criterion 16 of the relay spec leaves open between the two directions, and the close WS_Record the highest sequence number.
10. THE Capture_Engine SHALL assign each WS_Record a Capture_Time no earlier than that of the connection's WS_Record with the next lower sequence number, including when the clock port returns an earlier time.
11. THE Capture_Engine SHALL assign ascending sequence numbers to the message WS_Records of each direction in the order the sending endpoint sent those Data_Messages.
12. IF a Data_Message is received after either endpoint has sent a close frame or dropped its transport, and before both directions have stopped, THEN THE Capture_Engine SHALL produce its WS_Record before the close WS_Record, with a lower sequence number.
13. IF one direction of a WebSocket has stopped and the other has not stopped within 5 seconds, THEN THE Capture_Engine SHALL produce the close WS_Record and no further WS_Record for that connection, and for a WebSocket carried over HTTP/1.1 THE Interceptor SHALL close both sides, while for a WebSocket carried by an HTTP2_Stream THE Interceptor SHALL continue the Byte_Exact_Relay.
14. IF the write of a Batch that holds WS_Records fails as specified in Requirement 2 criterion 4 of the spool spec, THEN THE Capture_Engine SHALL NOT reuse the sequence numbers of those WS_Records and SHALL keep numbering later WS_Records from the next sequence number.
15. WHILE a WebSocket connection remains open, THE Spool_Writer SHALL place each open and message WS_Record in a Batch_File in the Ready_Area without waiting for the connection to end, within the bound of Requirement 4 criterion 9 of the spool spec.

### Requirement 4: Server-Sent Events capture

**User Story:** As an ingest author, I want each SSE stream recorded as an open record, one record per event, and a close record, so that I can process long-lived event streams incrementally and rebuild the exact response body.

#### Acceptance Criteria

1. WHEN the Interceptor receives the response headers of an intercepted HTTP response that begins an SSE_Stream, THE Capture_Engine SHALL produce one SSE_Record of kind open containing the Connection_Identifier, the Exchange_Number, the sequence number 0, the request method, the absolute request URL, the request protocol version, the request headers, the request body bytes received before the response headers with a marker when incomplete, every Interim_Response in received order, the response status code and headers, the Content-Encoding codings removed from the SSE_Body in their listed order (an empty list when none), and the Capture_Time.
2. THE Capture_Engine SHALL record each SSE_Stream only as SSE_Records and SHALL produce no HTTP_Record for its exchange.
3. IF an intercepted HTTP response has the text/event-stream media type and its Content-Encoding lists a coding other than a Decodable_Coding or identity, or lists any coding other than identity while Content_Decoding is disabled, THEN THE Capture_Engine SHALL record the exchange as an HTTP_Record instead of an SSE_Stream.
4. WHEN the SSE_Body completes an SSE_Event, THE Capture_Engine SHALL produce exactly one SSE_Record of kind event containing the Connection_Identifier, the sequence number, the bytes of that SSE_Event including its terminating blank line, and the Capture_Time.
5. WHEN an SSE_Stream ends because the upstream completes the response body, the client disconnects, or the upstream connection or a read fails, whichever the Interceptor observes first, THE Capture_Engine SHALL produce exactly one SSE_Record of kind close containing the Connection_Identifier, the sequence number, the Capture_Time, the count of event SSE_Records produced for the stream, the SSE_Body bytes after the last complete SSE_Event (empty when none), every response Trailer in received order, the request body bytes received after the response headers (empty when none) with a marker when the request body is incomplete, and the end reason (normal end, client disconnect, upstream error, decode error, or capture error), with a non-empty error description for every reason other than normal end and client disconnect.
6. IF decoding the Content-Encoding of an SSE_Stream's response body fails, THEN THE Capture_Engine SHALL treat the SSE_Body as ending at the last byte decoded before the failure, and the close SSE_Record SHALL have the end reason decode error and SHALL carry every response body byte, as received after removal of Message_Framing, from the first byte that could not be decoded through the last byte received.
7. THE Capture_Engine SHALL give the open SSE_Record the sequence number 0, each later SSE_Record of the stream a sequence number exactly one greater than the previous one in SSE_Body order, and the close SSE_Record the highest sequence number.
8. THE Capture_Engine SHALL define the Capture_Time of an SSE_Record as: for open, the time the Interceptor began receiving the request; for event, the time it received the response bytes whose decoding completed the SSE_Event, or the time the SSE_Body ended when the end completed it; for close, the time the stream ended or capture stopped.
9. THE Capture_Engine SHALL assign each SSE_Record a Capture_Time no earlier than that of the stream's SSE_Record with the next lower sequence number.
10. WHEN the Capture_Engine begins a new SSE_Stream, including a reconnection to a URL used by an earlier stream, THE Capture_Engine SHALL assign it a Connection_Identifier that differs from that of every other WebSocket connection and SSE_Stream captured, including those captured before a restart.
11. IF the write of a Batch that holds SSE_Records fails as specified in Requirement 2 criterion 4 of the spool spec, THEN THE Capture_Engine SHALL NOT reuse the sequence numbers of those SSE_Records and SHALL keep numbering later SSE_Records from the next sequence number.
12. WHILE an SSE_Stream remains open, THE Spool_Writer SHALL place each open and event SSE_Record in a Batch_File in the Ready_Area without waiting for the stream to end, within the bound of Requirement 4 criterion 9 of the spool spec.

### Requirement 5: Compressed WebSocket message decoding

**User Story:** As an ingest author, I want a WebSocket message that is a single gzip or zlib stream also given in decoded form, so that I can read application-compressed messages without losing the original bytes.

#### Acceptance Criteria

1. WHEN a WebSocket Data_Message consists entirely of one complete gzip stream (RFC 1952) or zlib stream (RFC 1950) that decompresses without error, leaves no trailing bytes, and produces at most 64 MiB, THE Capture_Engine SHALL include a decoded field holding the inflated bytes, encoded and labeled under Requirement 5 criteria 3 and 4 of the http-capture spec, with the removed format labeled "gzip" or "zlib", while keeping the original payload field unchanged. IF decompression fails, ends early, leaves trailing bytes, or exceeds 64 MiB, THEN THE Capture_Engine SHALL include no decoded field.

### Requirement 6: Verification

**User Story:** As a maintainer, I want strong automated checks on the self-built WebSocket parser and SSE splitter, so that I can trust them without third-party libraries behind them.

#### Acceptance Criteria

1. THE Workspace SHALL include property-based tests for the WebSocket Passive_Parser and the SSE splitter that check chunking independence: for all valid inputs, any split of the input into slices yields the same events as one slice.
2. THE Workspace SHALL include a fuzz target for the WebSocket Passive_Parser and one for the SSE splitter, and CI SHALL run each for at least 60 seconds without a panic, hang, or out-of-memory failure.
3. THE Workspace SHALL include conformance tests for the WebSocket Passive_Parser using Autobahn test suite cases.
4. THE Workspace SHALL include an integration test that sends WebSocket and SSE traffic over HTTP/1.1 through MITM_Logger to a local test server, and checks that each peer receives exactly the bytes the other sent and that the WS_Records and SSE_Records hold exactly the messages and events sent, in order.
5. WHEN this spec is complete, THE Workspace SHALL have a passing CI run of every command in Requirement 1 criterion 10 of the foundation spec and of every test this spec adds.
