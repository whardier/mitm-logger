# Requirements Document

## Introduction

This spec defines the passive parser contract that every self-built protocol handler follows, and delivers the first handler built to it: the HTTP/1.0 and HTTP/1.1 parser, as a pure library with no network or filesystem access. The relay spec uses its request-head parsing, and the http-capture spec uses the whole parser.

This spec builds on the foundation spec.

The system overview and the order of the specs are in `.kiro/steering/project/overview.md`. A cross-reference to another spec names it, as in "Requirement 2 criterion 4 of the spool spec", where the spec named X is `.kiro/specs/mitm-logger-X`.

## Glossary

Every term written with capitals and underscores, such as Passive_Parser or Batch_File, is defined once for all specs of this project in `.kiro/steering/project/glossary.md`. This spec introduces no term outside that glossary.

## Requirements

### Requirement 1: Passive parser contract

**User Story:** As a maintainer, I want every protocol handler to follow one contract, so that a parsing bug can never alter or break the traffic being relayed.

#### Acceptance Criteria

1. THE Passive_Parser SHALL accept input as arbitrary byte slices of any length, including one byte at a time, and SHALL emit the same Passive_Events regardless of how the input is split.
2. THE Passive_Parser SHALL be a synchronous state machine that performs no I/O and holds no reference to a socket, a file, or a clock.
3. THE Passive_Parser SHALL NOT produce any bytes intended for either peer.
4. WHEN the Passive_Parser receives input that violates its protocol, THE Passive_Parser SHALL emit one error event describing the violation and the byte offset, and SHALL then enter a terminal state in which it ignores further input.
5. IF a Passive_Parser enters its terminal state, THEN THE Interceptor SHALL continue the Byte_Exact_Relay for that connection without interruption.
6. THE Passive_Parser SHALL impose no limit on the size of a header block, a header field, a frame, a message, or a body, SHALL emit body and payload bytes as they arrive instead of buffering a whole body or message, and SHALL buffer only what it needs to complete the current line, header block, or frame header.
7. THE Passive_Parser SHALL emit header names and values as byte sequences in received order, preserving name case and repeated fields.
8. THE Passive_Parser SHALL never panic on any input.
9. FOR ALL valid byte streams, THE Passive_Parser SHALL emit Passive_Events from which the original message structure (start line or frame headers, field order, and body boundaries) can be reconstructed without loss.
10. WHERE a Passive_Parser consumes both directions of a connection, THE Passive_Parser SHALL accept each direction as its own ordered byte stream, SHALL emit the same Passive_Events for each direction however the input of the two directions is interleaved, and SHALL use the other direction only for what protocol framing requires: the request method and upgrade state that determine a response's body framing, and the pairing of each response with its request.
11. WHEN a Passive_Parser receives input that deviates from its protocol but still determines the framing of the current message with certainty, THE Passive_Parser SHALL emit one anomaly event describing the deviation and the byte offset, SHALL continue parsing, and SHALL enter its terminal state under criterion 4 only when the framing cannot be determined.

### Requirement 2: HTTP/1.0 and HTTP/1.1 parsing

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
13. THE HTTP/1.x Passive_Parser SHALL treat as anomalies under Requirement 1 criterion 11 a bare LF line ending, obsolete line folding, whitespace between a header name and the colon, an octet in a field value that RFC 9110 does not allow, and a missing reason phrase, and SHALL emit the header or line as received.

### Requirement 3: Verification

**User Story:** As a maintainer, I want strong automated checks on the self-built HTTP/1.x parser, so that I can trust it without a third-party library behind it.

#### Acceptance Criteria

1. THE Workspace SHALL include property-based tests for the HTTP/1.x Passive_Parser that check chunking independence: for all valid inputs, any split of each direction's input into slices, and any interleaving of the two directions, yields the same Passive_Events as one slice per direction.
2. THE Workspace SHALL include a fuzz target for the HTTP/1.x Passive_Parser, and CI SHALL run it for at least 60 seconds without a panic, hang, or out-of-memory failure.
3. WHEN this spec is complete, THE Workspace SHALL have a passing CI run of every command in Requirement 1 criterion 10 of the foundation spec and of every test this spec adds.
