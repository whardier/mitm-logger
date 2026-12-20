---
title: MITM Logger Glossary
description: "Defines every MITM Logger term once, for all specs of this project"
category: project
tags:
inclusion: always
applicableTo:
version: 1.0.0
---

## Core Principle

Every MITM Logger spec, design, task list, and source comment uses the terms below with exactly these meanings. A term is defined here once and never redefined in a spec.

## Rules

- Use a glossary term, with its capitals and underscores, wherever its meaning is intended.
- When a spec needs a new term or changes a meaning, change this file in the same commit as the spec.
- References in this file name the spec that owns the requirement, where the spec named X is `.kiro/specs/mitm-logger-X`.

## Terms

- **MITM_Logger**: The complete proxy process defined by the specs of this project, including all subsystems below.
- **Workspace**: The Cargo workspace at the repository root that contains every MITM_Logger crate.
- **Wire_Crate**: A Workspace crate that implements one wire protocol (HTTP/1.x, HTTP/2 with HPACK, or WebSocket) as a Passive_Parser, with no network or filesystem access.
- **Passive_Parser**: A Wire_Crate component that consumes a copy of the bytes flowing in one direction, or in each of the two directions, of one connection and emits typed events, without ever producing bytes that are sent to a peer.
- **Interceptor**: The subsystem that accepts client connections, terminates TLS from the client, opens one Paired_Upstream_Connection, relays decrypted bytes unchanged in both directions, and passes a copy of those bytes to the Capture_Engine.
- **Host_Filter**: The subsystem that decides, per connection, whether to intercept or tunnel, from the configured host allow list.
- **Proxy_Listener**: A listen address on which MITM_Logger acts as an HTTP proxy: it accepts CONNECT requests, plaintext proxy requests in absolute form, and direct requests for the CA certificate.
- **Transparent_Listener**: A listen address on which MITM_Logger accepts connections that the client believes go straight to the upstream server, for example after DNS redirection, and takes the Target host from the TLS server name or the Host header.
- **Target**: The upstream host and port of a client connection, identified as specified in Requirement 1 of the relay spec.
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
- **Leaf_Certificate**: A certificate signed by the CA that MITM_Logger presents to the client in place of one upstream server certificate, carrying that certificate's subject alternative names.
- **Normalized_Host**: The Target host of a connection, held as arbitrary bytes. It comes from untrusted client input and is not required to be valid UTF-8, valid text in any encoding, or non-empty. It is formed from the received host in this order: the port is removed; an IPv6 literal that arrived without brackets is wrapped in brackets; one trailing "." is removed if present; and the ASCII letters A to Z are converted to lowercase, with every other byte, including every non-ASCII byte, left unchanged. An IPv6 literal always carries its brackets (for example `[::1]`), whether the Target came from a CONNECT authority, a Host header, a server name, or a socket address, so that a reader knows the value is an IPv6 literal before it parses it as one. An IPv4 literal is dotted-decimal. A Record stores the Normalized_Host as UTF-8 text when its bytes are valid UTF-8, and otherwise as labelled base64 that decodes to exactly the same bytes. Every Session has exactly one Normalized_Host, and the Normalized_Host of a Record is that of its Session.
- **Plain_DNS_Name**: A Normalized_Host that consists of one or more dot-separated non-empty labels made only of lowercase ASCII letters, ASCII digits, and hyphens, with a total length of at most 253 bytes. IPv4 dotted-decimal literals are Plain_DNS_Names; IPv6 literals are not, because their brackets and colons are not label bytes.
- **Tunnel**: To relay a connection's bytes without terminating TLS or observing plaintext.
- **Intercept**: To terminate TLS from the client, pair the client connection with one Paired_Upstream_Connection that offers the client's server name and ALPN_Protocol list, give the client the ALPN_Protocol that the upstream server selected, and observe the plaintext relayed unchanged between the two.
- **ALPN_Protocol**: A protocol identifier in the TLS Application-Layer Protocol Negotiation extension (RFC 7301), such as "http/1.1", "http/1.0", or "h2".
- **Byte_Exact_Relay**: A relay in which each peer receives exactly the bytes the other peer sent, with the same content and order, and with no re-encoding, re-framing, or reordering.
- **Intercepted_TLS_Connection**: A client connection that the Host_Filter intercepts and on which the Interceptor has completed the TLS handshakes with both the client and the Paired_Upstream_Connection.
- **Paired_Upstream_Connection**: The single upstream connection (TLS for an Intercepted_TLS_Connection, plaintext for a plaintext pairing) that the Interceptor opens for one client connection and uses for that client connection only.
- **Session**: One pairing of a client connection with one Paired_Upstream_Connection whose traffic the Capture_Engine parses: an Intercepted_TLS_Connection, or a plaintext pairing. A plaintext client connection that changes Target begins a new Session under Requirement 2 criterion 2 of the http-capture spec.
- **Session_Identifier**: The identifier that the Capture_Engine assigns to one Session, unique across every Session that MITM_Logger captures, including those captured before a restart, and distinct from every Connection_Identifier.
- **Exchange_Number**: The number that the Capture_Engine assigns to each HTTP exchange of a Session: 0 for the first, and one greater for each later exchange in the order the Capture_Engine began capturing them, including exchanges recorded as a WebSocket open or as an SSE_Stream, and Pushed_Exchanges. It is never reused within the Session.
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
- **Capture_Time**: The UTC time, read through the clock port, at which the Interceptor observed the event that a Record describes, as defined in Requirement 3 criterion 4 of the http-capture spec, Requirement 3 criterion 8 of the ws-sse spec, Requirement 4 criterion 8 of the ws-sse spec, and Requirement 4 criterion 8 of the http-capture spec.
- **Record_Identifier**: The unique identifier of a Record, stored in the Record's Element and formed as specified in Requirement 1 of the spool spec.
- **Element**: The YAML 1.2 document in a Batch_File, whose root is a mapping, that holds one Record.
- **Batch**: An ordered list of the Elements of one Batch_Key that the Spool_Writer writes to one file in the Tmp_Area and moves into the Ready_Area as one Batch_File. A Batch opens when its first Element is appended.
- **Batch_Key**: The grouping that selects a Record's Batch: each WebSocket connection for its WS_Records, each SSE_Stream for its SSE_Records, each Normalized_Host for its HTTP_Records, and for Session_Records each Normalized_Host by default, or each Session where per-session Session batching is configured.
- **Batch_File**: The file that holds one Batch as one YAML 1.2 stream with one document per Element, zstd-compressed where compression is enabled, named with the Batch_Identifier and the extension ".yaml" or ".yaml.zst".
- **Batch_Identifier**: The unique name of a Batch, equal to its Batch_File name with the extension removed.
- **Batch_Open_Time**: The UTC time, read through the clock port, at which the first Element was appended to a Batch, replaced by the Batch_Open_Time of the same Batch_Key's previous Batch in the same run when the reading is earlier, so that Batch_Open_Times are non-decreasing per Batch_Key.
- **Batch_Record_Limit**: The configured maximum number of Elements in one Batch; 1,000 when none is configured.
- **Batch_Age_Limit**: The configured maximum time, in whole seconds, from the first Element appended to a Batch until the Batch is finalized; 60 seconds when none is configured.
- **Batch_Byte_Limit**: The configured serialized size of a Batch, in bytes before compression, at which the Spool_Writer finalizes it; 64 MiB when none is configured. It is a finalization trigger and not a limit on what is captured.
- **Finalize**: To close a Batch to further Elements so that its Batch_File can be completed and moved into the Ready_Area.
- **Spool**: The root directory at the configured Spool path that contains the Tmp_Area, the Ready_Area, and the Journal_Directory.
- **Tmp_Area**: The `tmp` subdirectory of the Spool, a single flat directory that is the staging area: it holds Staging_Files only, and a Consumer ignores it.
- **Ready_Area**: The `ready` subdirectory of the Spool and every directory and file beneath it; a Consumer reads only from here.
- **Host_Directory**: A directory directly under the Ready_Area root whose name derives from one Normalized_Host.
- **Kind_Directory**: A directory directly under a Host_Directory, named "http", "ws", "sse", or "session".
- **Payload_Directory**: The directory named "payload" directly under a Host_Directory, a single flat directory that holds the Payload_Files of that host's Records.
- **Time_Bucket**: The leaf directory `<Kind_Directory>/<YYYYMMDD>/<HH>/<MM>` that covers one UTC minute, with every numeric field zero-padded to its full width.
- **Finalize_Time**: The UTC time that selects a Batch_File's Time_Bucket, defined in Requirement 3 of the spool spec.
- **Seal_Grace_Period**: The fixed period of 5 seconds after the end of a Time_Bucket's UTC minute.
- **Sealed_Time_Bucket**: A Time_Bucket for which the system clock reads later than the start of its UTC minute plus 60 seconds plus the Seal_Grace_Period.
- **Graceful_Shutdown**: An exit in which MITM_Logger runs its shutdown handling; an abrupt termination (SIGKILL, an unhandled crash or panic, or an out-of-memory kill) is not a Graceful_Shutdown.
- **Inline_Payload_Limit**: The configured size, in bytes, up to which a captured payload is held in memory and written inline in its Element; 1 MiB (1,048,576 bytes) when none is configured. A larger payload is kept in a Spill_File and stored as a Payload_File. It is not a limit on captured size.
- **Spill_File**: A file in the Tmp_Area that holds the bytes of one captured payload larger than the Inline_Payload_Limit, until MITM_Logger moves it into the Ready_Area as a Payload_File or deletes it.
- **Payload_File**: A file in a Payload_Directory that holds exactly the captured bytes of one payload larger than the Inline_Payload_Limit, with no encoding, framing, or compression, named as specified in Requirement 8 of the spool spec.
- **Staging_File**: A file in the Tmp_Area that is not yet valid for a Consumer: an in-progress Batch_File, a Spill_File, a Landing_Manifest, or a startup check file.
- **Landing_Manifest**: A Staging_File, one per Batch, that lists the path relative to the Spool path of every Payload_File and Batch_File that the Batch has moved, or is about to move, into the Ready_Area, and that exists until the Batch's Journal_Line has been appended.
- **Journal_Directory**: The `journal` subdirectory of the Spool.
- **Journal_File**: A file in the Journal_Directory, created by one MITM_Logger process and appended to by that process only, that holds one Journal_Line for each Batch_File the process moved into the Ready_Area and, when the process closed it, one Journal_Closing_Line as its last line, named as Requirement 9 of the spool spec specifies. A Journal_File is final, and a Consumer or an external tool may read, compress, move, or delete it, when the Journal_Directory holds a Journal_File with a later 26-character timestamp in its name, or when it ends with a Journal_Closing_Line (Requirement 9 criterion 19 of the spool spec). It is a hint for a Consumer and not a record of authority.
- **Journal_Line**: The path of one Batch_File relative to the Spool path, using "/" as the separator, followed by one LF byte. A Journal_Line always begins with `ready/`. Bytes at the end of a Journal_File that are not followed by an LF byte are not a Journal_Line, and neither is a Journal_Closing_Line.
- **Journal_Closing_Line**: The last line that the Spool_Writer appends to a Journal_File that it closes through built-in rotation, SIGHUP, or Graceful_Shutdown: the bytes `#closed `, the reason `rotation`, `sighup`, or `shutdown`, and one LF byte, as Requirement 9 criterion 18 of the spool spec specifies. It begins with `#`, so a Consumer skips it, and nothing follows it in the file. It is not written on abrupt termination, on power loss, or to a Journal_File replaced after a failed append.
- **Redacted_Header_Names**: The configured list of header names whose values the Redactor replaces; by default Authorization, Cookie, Set-Cookie, and Proxy-Authorization.
- **Redaction_Marker**: The fixed value that the Redactor writes in place of each redacted header value, identical regardless of the original value's content or length.
- **Content_Decoding**: The configurable behavior, enabled by default, in which the Capture_Engine removes the Content-Encoding of captured HTTP bodies before recording them.
- **Decodable_Coding**: One of the content codings gzip, deflate, br, and zstd.
- **Config_File**: The persisted MITM_Logger configuration file.
- **Steering_Directory**: The `.kiro/steering` directory of the repository.
- **Steering_Document**: A Markdown file under the Steering_Directory that gives persistent development or testing guidance to the Kiro agent in this repository and in later specs.
- **Development_Steering**: The Steering_Documents that state how code is written in this repository: the hexagonal Port and Adapter rules, the Passive_Parser contract, error handling, crate naming and publishing policy, and dependency policy.
- **Testing_Steering**: The Steering_Documents that state how code is verified in this repository: property-based, fuzz, conformance, integration, crash, and in-memory Port double testing.
