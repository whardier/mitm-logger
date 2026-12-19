# Requirements Document

## Introduction

This spec delivers the connection pipeline with no capture attached: the proxy and transparent listeners, target identification, host selection and tunneling, TLS interception with protocol mirroring and upstream verification, leaf certificate issuance, the certificate retrieval endpoint, and the byte-exact relay with the tap that later specs attach capture to. Plaintext HTTP proxying arrives with the http-capture spec.

This spec builds on the foundation and wire-http1 specs.

The system overview and the order of the specs are in `.kiro/steering/project/overview.md`. A cross-reference to another spec names it, as in "Requirement 2 criterion 4 of the spool spec", where the spec named X is `.kiro/specs/mitm-logger-X`.

## Glossary

Every term written with capitals and underscores, such as Passive_Parser or Batch_File, is defined once for all specs of this project in `.kiro/steering/project/glossary.md`. This spec introduces no term outside that glossary.

## Requirements

### Requirement 1: Listeners and target identification

**User Story:** As an operator, I want to reach the proxy either by setting `http_proxy` and `https_proxy` or by redirecting DNS to it on ports 80, 443, and any others, so that both paths feed one connection pipeline with the same interception, relay, and capture.

#### Acceptance Criteria

1. THE MITM_Logger SHALL accept connections on every configured Proxy_Listener and every configured Transparent_Listener, each a distinct address and port, and WHERE no listener is configured, THE MITM_Logger SHALL open one Proxy_Listener on a documented loopback address and port.
2. IF a configured listener address cannot be bound, THEN THE MITM_Logger SHALL write an error naming the address and the cause and exit at startup with a non-zero status without accepting any connection.
3. THE Proxy_Listener SHALL accept proxy requests over HTTP/1.x only and SHALL require no proxy authentication.
4. WHEN a client sends a CONNECT request to a Proxy_Listener, THE Interceptor SHALL take the Target from the request's authority, answer with a 2xx response that has no body, and then handle the bytes that follow on that connection through the same connection pipeline, and with the same behavior, as a connection accepted on a Transparent_Listener whose Target is already known.
5. IF a request on a Proxy_Listener is a CONNECT request without a valid authority, or cannot be parsed as an HTTP/1.x request head, THEN THE Interceptor SHALL answer with a 400 response, close the connection, and produce no Record.
6. WHEN a client sends a plaintext request in absolute form to a Proxy_Listener, THE Interceptor SHALL take the Target from the host and port of the request target, with port 80 when it names none, and handle the connection under Requirement 2 criteria 1 to 3 of the http-capture spec.
7. THE Interceptor SHALL classify each connection, from the first bytes the client sends on a Transparent_Listener or after a CONNECT response, as TLS (a ClientHello), cleartext HTTP/2 (the connection preface), or HTTP/1.x (a request line), and SHALL relay every byte it read for classification unchanged as part of the connection.
8. WHEN a connection accepted on a Transparent_Listener begins with a TLS ClientHello, THE Interceptor SHALL read the ClientHello without completing a handshake, take the Target host from its server name, and take the Target port from the port configured for that listener, which is the listener's own port when none is configured.
9. WHEN a connection accepted on a Transparent_Listener begins with an HTTP/1.x request, THE Interceptor SHALL take the Target host from the request's Host header and the Target port from the port configured for that listener, and handle the connection under Requirement 2 criteria 1 to 3 of the http-capture spec.
10. IF a connection accepted on a Transparent_Listener gives no Target host (a ClientHello without a server name, an HTTP/1.x request without a Host header, a cleartext HTTP/2 preface, or first bytes that match no known protocol), THEN THE Interceptor SHALL close the connection, write a log entry naming the listener and the cause, and produce no Record.
11. IF the first bytes after a CONNECT response match no known protocol, or the client sends no byte within the configured protocol detection wait (3 seconds when none is configured), THEN THE MITM_Logger SHALL Tunnel the connection to the CONNECT Target whatever the Host_Filter decided, produce no Record for it, and write a log entry naming the host and the cause, so that protocols in which the server speaks first keep working.
12. WHEN the ClientHello that follows a CONNECT carries a server name that differs from the CONNECT Target host, THE Interceptor SHALL keep the CONNECT Target as the Target and the Normalized_Host, SHALL offer upstream the client's server name as Requirement 3 criterion 1 specifies, and SHALL verify the upstream certificate against that server name as Requirement 3 criterion 10 specifies.
13. THE Host_Filter SHALL decide from the Target host alone, and WHEN it tunnels a connection accepted on a Transparent_Listener, THE MITM_Logger SHALL relay every byte to the Target, including the bytes read for classification, without terminating TLS.
14. THE Interceptor SHALL connect each Paired_Upstream_Connection and each Tunnel to the Target host and port, resolving the host through the operating system resolver, and WHERE an upstream address override is configured for that host, THE Interceptor SHALL connect to the configured address instead, with no change to the Target, the server name offered, the certificate verification, or the Normalized_Host.
15. IF the address to which the Interceptor would connect for a Target is an address and port on which MITM_Logger itself listens, THEN THE Interceptor SHALL close the client connection, write a log entry naming the host and stating that it resolves to MITM_Logger itself, and produce no Record, so that redirected DNS cannot make MITM_Logger connect to itself.
16. THE MITM_Logger SHALL apply every interception, relay, and capture behavior that the specs of this project define identically to a connection whichever kind of listener accepted it.

### Requirement 2: Host selection and tunneling

**User Story:** As an operator, I want to intercept only named services, so that unrelated traffic passes untouched and unrecorded.

#### Acceptance Criteria

1. WHERE a host allow list with at least one non-blank entry is configured, WHEN a client requests a connection to a target host whose Normalized_Host, compared case-insensitively against each entry with surrounding whitespace removed, equals a listed host or ends with "." followed by a listed host, THE Host_Filter SHALL intercept the connection (for a listed host example.com, the targets example.com, EXAMPLE.com:8443, example.com., and api.eu.example.com match, and badexample.com and example.com.net do not).
2. WHERE a host allow list with at least one non-blank entry is configured, WHEN a client requests a connection to a target host that matches no entry, THE Host_Filter SHALL Tunnel the connection.
3. WHERE no allow list is configured or the allow list contains only blank entries, WHEN a client requests a connection, THE Host_Filter SHALL intercept the connection.
4. WHILE a connection is tunneled, THE MITM_Logger SHALL relay its bytes unmodified in both directions, so that the client receives the upstream server's own certificate and no certificate signed by the CA.
5. WHEN the Host_Filter tunnels a connection, THE Spool_Writer SHALL write no Record for it to the Tmp_Area or the Ready_Area and SHALL create no directory in the Ready_Area for it.
6. IF a non-blank allow list entry, with surrounding whitespace removed, is not a dot-separated sequence of non-empty labels made only of ASCII letters, digits, and hyphens with a total length of at most 253, THEN THE MITM_Logger SHALL exit at startup with a non-zero status and an error naming the entry, before accepting any connection.

### Requirement 3: TLS interception, protocol mirroring, and byte-exact relay

**User Story:** As an operator, I want each intercepted connection to use exactly the protocol the upstream server selected and to pass through unchanged, so that clients and servers behave as they would without the proxy and MITM Logger only observes.

#### Acceptance Criteria

1. WHEN the Host_Filter intercepts a connection and the client sends a TLS ClientHello, THE Interceptor SHALL, before completing the TLS handshake with the client, open exactly one Paired_Upstream_Connection to the Target that offers the server name from the client's ClientHello (none when the client sent none) and the client's ALPN_Protocol list in the same order (none when the client sent none).
2. WHEN the upstream TLS handshake completes, THE Interceptor SHALL complete the client handshake with a Leaf_Certificate and exactly the ALPN_Protocol that the upstream server selected, or with no ALPN_Protocol when the upstream server selected none.
3. THE Interceptor SHALL carry all traffic of each Intercepted_TLS_Connection over its Paired_Upstream_Connection only, with no connection pooling, no sharing of an upstream connection between client connections, no protocol upgrade or downgrade initiated by MITM_Logger, and no translation between HTTP/1.x and HTTP/2.
4. WHILE an Intercepted_TLS_Connection is open, THE Interceptor SHALL provide a Byte_Exact_Relay between the client and the Paired_Upstream_Connection, including HTTP/1.x Message_Framing, HTTP/2 frames, HPACK-encoded header blocks, SETTINGS frames, flow-control updates, WebSocket frames, and all headers including hop-by-hop headers.
5. THE Interceptor SHALL pass a copy of each relayed chunk, tagged with its direction, to the Capture_Engine, and THE Capture_Engine SHALL produce the Records of an Intercepted_TLS_Connection only by parsing that copy.
6. THE Interceptor SHALL forward each chunk to its peer without waiting for the Capture_Engine to process the copy.
7. WHILE the Interceptor relays an HTTP body, THE Interceptor SHALL forward the body bytes as they arrive, so that each byte reaches the receiving peer within 1 second of the Interceptor receiving it while that peer is accepting data.
8. IF the upstream server selects an ALPN_Protocol other than "http/1.1", "http/1.0", and "h2", THEN THE Interceptor SHALL relay the connection as in criterion 4, THE Capture_Engine SHALL produce no Record for it, and THE MITM_Logger SHALL write a log entry naming the host and the selected ALPN_Protocol.
9. IF opening the Paired_Upstream_Connection fails, its TLS handshake fails, or the client handshake fails, THEN THE Interceptor SHALL close the client connection and any Paired_Upstream_Connection opened for it, write a log entry naming the host and the failure cause, and produce no Record for that connection.
10. WHEN the Interceptor completes the TLS handshake of a Paired_Upstream_Connection, THE Interceptor SHALL verify the upstream certificate chain against the operating system trust store and the server name it offered, or the target host when it offered none.
11. WHERE an upstream CA file is configured, THE Interceptor SHALL also trust every certificate in that PEM file as a trust anchor when verifying upstream servers.
12. IF the configured upstream CA file cannot be read or contains no PEM certificate, THEN THE MITM_Logger SHALL write an error naming the file and exit at startup with a non-zero status without accepting any connection.
13. IF verifying an upstream certificate fails, THEN THE Interceptor SHALL treat the connection as a failed handshake under criterion 9 and name the verification failure in the log entry.
14. THE MITM_Logger SHALL provide no configuration that disables upstream certificate verification.
15. IF a Passive_Parser or the Capture_Engine cannot parse the relayed bytes of an Intercepted_TLS_Connection, THEN THE Interceptor SHALL continue the Byte_Exact_Relay until either side closes the connection, and then close the other side.
16. THE Interceptor SHALL pass the copies of each direction to the Capture_Engine in the order that direction's bytes were relayed, and need not preserve any order between the two directions. THE Capture_Engine SHALL NOT fail, stop, or discard bytes because of the order in which the two directions' copies arrive, SHALL wait for a request head before parsing the response bytes that answer it, and SHALL accept response bytes, including a complete response, that arrive before the request is complete.
17. THE MITM_Logger SHALL never delay, pause, or close a relayed connection because the Capture_Engine or the Spool_Writer is behind, and SHALL never discard captured bytes for that reason. THE MITM_Logger SHALL write captured bytes that are waiting for disk to the Tmp_Area as fast as the filesystem accepts them, releasing their memory as it does, and SHALL hold the bytes not yet written in memory with no limit, on the stated assumption that the host has enough memory and disk for the traffic it carries.

### Requirement 4: Leaf certificate issuance

**User Story:** As an operator, I want certificates created quickly per host, so that intercepted connections start without noticeable delay.

#### Acceptance Criteria

1. WHEN the Interceptor terminates TLS for an Intercepted_TLS_Connection, THE CA_Provider SHALL supply a Leaf_Certificate that is signed by the CA, carries every DNS name and IP address subject alternative name of the upstream server certificate that the Interceptor verified under Requirement 3 criterion 10 (wildcard names included, unchanged) and no other name, is marked for TLS server authentication, is valid at the time of the handshake, and has a validity period of at most 397 days, so that a client that trusts the CA accepts the Leaf_Certificate for exactly the names for which it would accept the upstream certificate, including when it decides whether to reuse the connection for another host name.
2. THE CA_Provider SHALL cache Leaf_Certificates in memory by the SHA-256 hash of the DER encoding of the upstream server certificate, and SHALL issue at most one Leaf_Certificate per upstream server certificate while a cached one remains valid.
3. WHEN several connections request a Leaf_Certificate for the same uncached upstream server certificate at the same time, THE CA_Provider SHALL issue one certificate and return it to all of them.
4. THE CA_Provider SHALL bound the certificate cache size by a configurable limit and SHALL evict the least recently used entry when the limit is reached.
5. IF the CA_Provider fails to supply a Leaf_Certificate for an intercepted host, THEN THE Interceptor SHALL close that client connection and any Paired_Upstream_Connection opened for it, produce no Record for that connection, write an error naming the host, and continue handling other connections.

### Requirement 5: Certificate retrieval endpoint

**User Story:** As an operator, I want to fetch the root certificate from a special URL on the proxy, so that I can import it on a device where I only have a browser.

#### Acceptance Criteria

1. WHEN a plain HTTP GET request addressed directly to a Proxy_Listener address, rather than forwarded through the proxy to another host, targets the configured certificate path, THE CA_Provider SHALL respond with status 200 and a body that is exactly one PEM certificate block holding the CA certificate and no private key material.
2. WHEN a plain HTTP GET request addressed directly to a Proxy_Listener address targets the root path "/", THE CA_Provider SHALL respond with status 200 and a plain text body containing the configured certificate path and the CA_Fingerprint, and no certificate or private key material.
3. WHEN the CA_Provider has loaded the CA during startup, THE MITM_Logger SHALL write one startup log entry containing the CA_Fingerprint and the certificate retrieval URL, formed from the http scheme, a Proxy_Listener address, and the configured certificate path, before it accepts its first proxied connection.
4. IF a direct request uses a method other than GET, or targets a path other than "/" and the configured certificate path, THEN THE CA_Provider SHALL respond with an error status and a body that contains no certificate data.
5. THE MITM_Logger SHALL write no Record for any request addressed directly to a Proxy_Listener address and answered by the CA_Provider.

### Requirement 6: Verification

**User Story:** As a maintainer, I want the relay proven byte-exact before any capture is attached, so that capture work can never be blamed for altered traffic.

#### Acceptance Criteria

1. THE Workspace SHALL include an integration test that sends HTTP/1.0 and HTTP/1.1 traffic and arbitrary byte streams, over TLS with each ALPN_Protocol outcome of Requirement 3 criteria 2 and 8, through the Interceptor to a local test server, and checks that each peer receives exactly the bytes the other sent.
2. THE Workspace SHALL include an integration test that a client trusting the CA completes a TLS handshake for an intercepted host without a certificate error, and that the client sees the upstream's own certificate for a tunneled host.
3. THE Workspace SHALL include an integration test that sends the same traffic through a Proxy_Listener (CONNECT) and through a Transparent_Listener (TLS selected by server name), and checks that the relay is byte-exact on both.
4. WHEN this spec is complete, THE Workspace SHALL have a passing CI run of every command in Requirement 1 criterion 10 of the foundation spec and of every test this spec adds.
