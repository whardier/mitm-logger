# Requirements Document

## Introduction

This spec delivers the first end-to-end capture path: it attaches the HTTP/1.x parser to the relay's tap, adds plaintext HTTP proxying, and produces HTTP exchange records and session records with lossless payload handling, content decoding, and header redaction, written through the spool.

This spec builds on the wire-http1, relay, and spool specs.

The system overview and the order of the specs are in `.kiro/steering/project/overview.md`. A cross-reference to another spec names it, as in "Requirement 2 criterion 4 of the spool spec", where the spec named X is `.kiro/specs/mitm-logger-X`.

## Glossary

Every term written with capitals and underscores, such as Passive_Parser or Batch_File, is defined once for all specs of this project in `.kiro/steering/project/glossary.md`. This spec introduces no term outside that glossary.

## Requirements

### Requirement 1: Capture attachment for HTTP/1.x

**User Story:** As an ingest author, I want capture attached to every intercepted HTTP/1.x connection without affecting the relay, so that a parse failure costs records and never traffic.

#### Acceptance Criteria

1. WHEN the upstream server selects "http/1.1" or "http/1.0", or selects no ALPN_Protocol, THE Capture_Engine SHALL parse the Intercepted_TLS_Connection as HTTP/1.x.
2. IF a Passive_Parser or the Capture_Engine cannot parse the relayed bytes of an Intercepted_TLS_Connection, THEN THE Capture_Engine SHALL write a log entry naming the host and the parse error, keep every Record already produced for that connection, produce the failure HTTP_Record of each exchange in progress as in Requirement 3 criteria 3 and 6, produce the close WS_Record of each open WebSocket and the close SSE_Record with end reason capture error of each open SSE_Stream, produce the close Session_Record with end reason capture stopped, and produce no further Record for that connection.

### Requirement 2: Plaintext HTTP proxying

**User Story:** As an operator, I want plaintext HTTP relayed unchanged and recorded per host, so that non-TLS traffic is captured with the same host separation as TLS traffic.

#### Acceptance Criteria

1. WHEN a client sends a plaintext HTTP/1.x request to an intercepted host, in absolute form on a Proxy_Listener or in origin form on a Transparent_Listener, THE Interceptor SHALL open one Paired_Upstream_Connection to the request's Target and provide a Byte_Exact_Relay between the client and it, with no change to the request line, the header fields, the HTTP version, or the Message_Framing, and THE Capture_Engine SHALL parse the pairing as a Session.
2. WHEN a later request on the same plaintext client connection names a Target with a different host or port, THE Interceptor SHALL, once the response to the earlier request is complete, close the current Paired_Upstream_Connection, end its Session with end reason target changed, apply the Host_Filter to the new Target, and open a new Paired_Upstream_Connection for it, which begins a new Session when the new Target is intercepted, so that every Session has exactly one Normalized_Host and all of its Records, including its own open and close Session_Records, are written under that host's Host_Directory only.
3. WHERE an allow list is configured, WHEN a client sends a plaintext HTTP request whose Target host matches no entry, THE MITM_Logger SHALL relay the request and the response as in criterion 1 without producing a Record.

### Requirement 3: HTTP exchange capture

**User Story:** As an ingest author, I want one record per HTTP exchange with the full request and response, so that I can reconstruct API calls.

#### Acceptance Criteria

1. WHEN an intercepted HTTP exchange that carries no SSE_Stream completes with both the request and the response fully received, THE Capture_Engine SHALL produce exactly one HTTP_Record containing the request method, the absolute request URL (scheme, host, any non-default port, path, and query string), the request protocol version ("HTTP/1.0", "HTTP/1.1", or "HTTP/2"), every request header name and value including repeated headers, the request body, every request Trailer in received order, the status code and header fields of every Interim_Response in received order, the response status code, every response header, the response body, and every response Trailer in received order. A message that carries no body SHALL have an empty body recorded.
2. WHERE Content_Decoding is enabled, WHEN the Capture_Engine decodes the complete body of an HTTP message whose Content-Encoding lists at least one Decodable_Coding and no coding other than a Decodable_Coding or identity, THE Capture_Engine SHALL store the body with every listed coding removed, label the removed codings in their listed order, and keep the Content-Encoding header value unchanged in the recorded headers.
3. IF an intercepted HTTP exchange fails before the response status code and headers are received because the client disconnects, the upstream connection fails, an HTTP/2 stream ends as in Requirement 2 criterion 10 of the http2 spec, or capture stops under Requirement 1 criterion 2, THEN THE Capture_Engine SHALL produce exactly one HTTP_Record containing the request method, URL, protocol version, headers, the request body bytes received before the failure, a marker that the request body is incomplete when it was, and a non-empty error description, and no response fields.
4. WHEN the Capture_Engine produces an HTTP_Record, THE Capture_Engine SHALL include the Record_Identifier, the Exchange_Number, the Capture_Time as the time the Interceptor began receiving the request (for a Pushed_Exchange, the PUSH_PROMISE frame), and the elapsed milliseconds from the Capture_Time to receipt of the last response byte or to the failure.
5. IF a captured HTTP message's Content-Encoding lists any coding other than a Decodable_Coding or identity, or decoding the body fails, or the body is incomplete, THEN THE Capture_Engine SHALL store the body bytes exactly as received after removal of Message_Framing, with no partially decoded output and no removed-coding label.
6. IF an intercepted HTTP exchange that carries no SSE_Stream fails after the response status code and headers are received and before the response body is fully received, THEN THE Capture_Engine SHALL produce exactly one HTTP_Record containing the request fields of criterion 1, the response status code and headers, the response body bytes received before the failure, a marker that the response body is incomplete, and a non-empty error description.
7. WHERE Content_Decoding is disabled, THE Capture_Engine SHALL store every captured HTTP body as received after removal of Message_Framing, with no coding removed.
8. THE Capture_Engine SHALL state in every HTTP_Record, for the request body and for the response body separately, whether the stored body was decoded and, when it was, the codings removed in their listed order.
9. WHEN the response of an intercepted HTTP exchange is fully received before its request is, THE Capture_Engine SHALL keep capturing the request and SHALL produce the HTTP_Record of criterion 1 when the request completes.
10. IF the response of an intercepted HTTP exchange that carries no SSE_Stream is fully received and the request then ends before it is fully received, because the client disconnects, the upstream connection fails, an HTTP/2 stream ends as in Requirement 2 criterion 10 of the http2 spec (including an RST_STREAM frame with error code NO_ERROR that the upstream server sends after an early response), or capture stops under Requirement 1 criterion 2, THEN THE Capture_Engine SHALL produce exactly one HTTP_Record containing the request fields of criterion 1 with the request body bytes received, a marker that the request body is incomplete, every response field of criterion 1 with no marker on the response body, and a non-empty error description naming the cause.

### Requirement 4: Session records

**User Story:** As an ingest author, I want one record stream per intercepted connection that says what the client offered, what the server chose, and how the connection changed over time, so that every other record can be read in the context of the connection that carried it.

#### Acceptance Criteria

1. WHEN the Capture_Engine begins parsing a Session, THE Capture_Engine SHALL produce one Session_Record of kind open containing the Session_Identifier, the sequence number 0, the Capture_Time, the scheme, the target authority as received, the server name from the ClientHello (none when absent), the client's ALPN_Protocol list in received order (none when absent), the ALPN_Protocol the upstream server selected (none when absent), the kind and address of the listener that accepted the connection, and the protocol parsed ("HTTP/1.x" or "HTTP/2").
2. WHEN the protocol of a Session changes, by an h2c upgrade or by an HTTP/1.1 WebSocket upgrade that the upstream server accepts, THE Capture_Engine SHALL produce one Session_Record of kind switch containing the Session_Identifier, the sequence number, the Capture_Time, the protocol before and after the change, and, for a WebSocket upgrade, the Connection_Identifier.
3. WHEN a Session ends, THE Capture_Engine SHALL produce exactly one Session_Record of kind close containing the Session_Identifier, the sequence number, the Capture_Time, the count of Exchange_Numbers assigned in the Session, and an end reason (client closed, upstream closed, target changed, error, capture stopped, or shutdown), with a non-empty error description for an error.
4. THE Capture_Engine SHALL include the Session_Identifier in every HTTP_Record, WS_Record, and SSE_Record captured from a Session, and the Exchange_Number in every HTTP_Record, open WS_Record, and open SSE_Record, so that a Consumer can detect a missing Record of a Session from a gap in the Exchange_Numbers or sequence numbers it holds.
5. THE Capture_Engine SHALL give the open Session_Record the sequence number 0, each later Session_Record of the Session a sequence number exactly one greater than the previous one, and each a Capture_Time no earlier than the previous one.
6. THE Spool_Writer SHALL by default batch the Session_Records of all Sessions of one Normalized_Host together, naming those Batches as it names HTTP Batches and placing them under the "session" Kind_Directory. WHERE per-session Session batching is configured, THE Spool_Writer SHALL instead batch, name, place, and finalize the Session_Records of each Session as it does the WS_Records of a WebSocket connection, using the Session_Identifier in place of the Connection_Identifier.
7. THE Capture_Engine SHALL produce no Session_Record for a connection that the Host_Filter tunnels or that ends under Requirement 3 criterion 9 of the relay spec before parsing begins.
8. THE Capture_Engine SHALL define the Capture_Time of a Session_Record as: for open, the time the Interceptor accepted the client connection, or for a Session begun under Requirement 2 criterion 2 the time it began receiving the request that started it; for settings and goaway, the time it received the last byte of the frame; for switch, the time it received the last byte of the response head that accepted the change; for close, the time the Session ended or capture stopped.
9. THE MITM_Logger SHALL impose no maximum duration, idle time, byte count, or Record count on a Session, a WebSocket connection, an SSE_Stream, or an HTTP exchange.
10. WHEN a Session ends, because its client connection and its Paired_Upstream_Connection are both closed or because its pairing ends under Requirement 2 criterion 2, THE Capture_Engine SHALL produce the final Records of the Session and of its exchanges, WebSocket connections, and SSE_Streams, and SHALL then release all tracking state held for them.

### Requirement 5: Lossless payloads and large bodies

**User Story:** As an operator, I want the exact original bytes preserved in every record, and large and streamed bodies relayed as they arrive without unbounded memory use, so that no captured byte is lost and the proxy stays responsive.

#### Acceptance Criteria

1. THE Capture_Engine SHALL preserve in the Record the complete captured bytes of every HTTP request body, HTTP response body, WebSocket Data_Message, SSE_Event, and the trailing and undecoded bytes of every close SSE_Record, with no byte truncated or discarded whatever the payload's size, except a payload affected by a Spill_File failure under criterion 7.
2. THE captured bytes of an HTTP body SHALL be the bytes received after removal of Message_Framing and of any Content-Encoding decoded under Requirement 3 criterion 2, up to the failure for an incomplete body. THE captured bytes of a Data_Message SHALL be its payload after reassembly, unmasking, and inflation where permessage-deflate applies.
3. WHEN the Capture_Engine stores inline a captured payload that is valid UTF-8 as defined by RFC 3629, including a zero-length payload, THE Capture_Engine SHALL store it as a UTF-8 string with the payload encoding label "utf8", regardless of the declared Content-Type or WebSocket opcode.
4. WHEN the Capture_Engine stores inline a captured payload that is not valid UTF-8, THE Capture_Engine SHALL store it as base64 text (RFC 4648 section 4 alphabet, "=" padding, no line breaks) with the payload encoding label "base64", regardless of the declared Content-Type or WebSocket opcode.
5. THE MITM_Logger SHALL write every inline payload field so that decoding it according to its label yields a byte sequence identical in length and content to the captured bytes, with no truncation, no byte substitution, no replacement of invalid sequences with U+FFFD, no line-ending conversion, and no Unicode normalization, including for payloads containing U+0000, other control characters, or a byte order mark.
6. WHILE MITM_Logger holds a captured payload, THE MITM_Logger SHALL keep each of its received form and its decoded form in memory while that form is at most the Inline_Payload_Limit, and SHALL keep a form that grows beyond the Inline_Payload_Limit in a Spill_File in the Tmp_Area, with a name unique within the Tmp_Area, holding in memory only the bytes not yet written to it as Requirement 3 criterion 17 of the relay spec specifies, and with no limit on the size of the Spill_File.
7. IF creating, writing, or reading back a Spill_File fails, THEN THE MITM_Logger SHALL continue relaying the affected connection without interruption, stop capturing that payload and release the memory held for it, append the Record that holds that payload to no Batch, write a log entry naming the Record_Identifier and the cause, and never reuse that Record's identifiers, Exchange_Number, or sequence number, so that no Record with an incomplete copy reaches the Ready_Area and the other Records of its Batch are unaffected.
8. WHEN the rename of a Batch_File into the Ready_Area completes, or the write of its Batch fails, THE MITM_Logger SHALL delete from the Tmp_Area every remaining Spill_File created for a Record in that Batch that was not moved into the Ready_Area as a Payload_File, within 1 second and before exiting at a Graceful_Shutdown, including a Spill_File of decoded bytes that the Record omits.
9. THE Capture_Engine SHALL record every header field, header block, Trailer, and Interim_Response in full and as received whatever its size, holding it in memory with no size limit and without a Spill_File.

### Requirement 6: Sensitive header redaction

**User Story:** As an operator, I want credentials in headers masked on disk, so that spooled records are safer to store and share.

#### Acceptance Criteria

1. WHERE redaction is enabled, WHEN the Capture_Engine produces a Record, THE Redactor SHALL replace each value, including an empty value, of every header whose name is in the Redacted_Header_Names (matched case-insensitively), in the request headers, response headers, Interim_Response fields, and Trailers of each HTTP_Record and each open and close SSE_Record, and in the handshake request and response headers of each open WS_Record, with the Redaction_Marker, keeping each header name and the number of occurrences unchanged, before the Spool_Writer appends the Record to a Batch.
2. WHERE redaction is disabled, THE Spool_Writer SHALL write every header name and value exactly as captured.
3. WHERE redaction is enabled, THE Redactor SHALL leave every header not in the Redacted_Header_Names, every HTTP body, every WebSocket payload, and every SSE_Event unchanged.
4. THE Interceptor SHALL forward every header to its peer with the value as received, whether redaction is enabled or disabled.
5. THE MITM_Logger SHALL treat redaction as enabled unless the configuration explicitly disables it.
6. WHERE the configuration lists additional header names to redact, THE MITM_Logger SHALL add them to the default Redacted_Header_Names.
7. WHERE the configuration replaces the Redacted_Header_Names, THE MITM_Logger SHALL use exactly the configured list, without the defaults.
8. IF a configured header name is empty or contains a character not allowed in an HTTP field name, THEN THE MITM_Logger SHALL write an error naming the name and exit at startup with a non-zero status without accepting any connection.

### Requirement 7: Verification

**User Story:** As a maintainer, I want the HTTP/1.x capture path checked end to end, so that what lands in the spool is exactly what crossed the wire.

#### Acceptance Criteria

1. THE Workspace SHALL include an integration test that sends HTTP/1.0 and HTTP/1.1 exchanges, including chunked, compressed, failed, and early-response exchanges, through MITM_Logger to a local test server, and checks that the Records in the Ready_Area hold exactly the bytes sent and that each peer received exactly the bytes the other sent.
2. THE Workspace SHALL include an integration test that sends the same traffic through a Proxy_Listener (CONNECT and absolute-form requests) and through a Transparent_Listener (TLS selected by server name and plaintext selected by Host header), and checks that the relay is byte-exact on both and that the Records are equal apart from identifiers, times, and listener fields.
3. THE Workspace SHALL include property-based tests that run the Capture_Engine with in-memory Port doubles over generated HTTP/1.x exchanges and check that each exchange yields exactly one HTTP_Record, with Exchange_Numbers and Session_Records as Requirement 4 specifies.
4. WHEN this spec is complete, THE Workspace SHALL have a passing CI run of every command in Requirement 1 criterion 10 of the foundation spec and of every test this spec adds.
