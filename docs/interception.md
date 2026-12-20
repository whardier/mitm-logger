# Interception

| Part | State | Delivered by |
|---|---|---|
| Everything on this page | Designed, not built | [relay](../.kiro/specs/mitm-logger-relay/design.md) |
| Plaintext HTTP proxying | Planned | http-capture (requirements only). The relay ships a handler that answers 501. |
| Capture attached to the tap | Planned | http-capture, ws-sse, http2 (requirements only) |

**Nothing here exists as code yet.** `mitm-logger run` opens no sockets. The design may change before it is built. The sections below follow the [relay design](../.kiro/specs/mitm-logger-relay/design.md), and each names the design section that defines it. The rules that the implementation must follow are in [relay-and-tap-contract.md](../.kiro/steering/project/relay-and-tap-contract.md), and the requirements are in the relay spec's `requirements.md`.

What exists today and that this design builds on: the [root CA](certificate-authority.md), the `Clock`, `FileSystem`, and `ProxyTransport` Ports in `mitm-ports`, and the HTTP/1.x parser in [wire-parsing.md](wire-parsing.md).

## What the Interceptor does

The Interceptor accepts client connections, identifies the Target, asks the Host_Filter whether to Tunnel or Intercept, and for an intercepted TLS connection pairs the client with exactly one Paired_Upstream_Connection. It relays the decrypted bytes unchanged in both directions, which makes the relay a Byte_Exact_Relay, and passes a copy to a tap. This spec delivers the pipeline with no capture attached.

## Listeners

A client reaches MITM_Logger in two ways. Both end in the same routing code (design: "The connection pipeline").

| Listener | Client believes | Target comes from |
|---|---|---|
| Proxy_Listener | It talks to an HTTP proxy (`http_proxy`, `https_proxy`) | The CONNECT authority, or the URL of a plaintext proxy request |
| Transparent_Listener | It talks straight to the upstream server, for example after DNS redirection | The TLS server name, or the `Host` header of a plaintext request. The port is the listener's own port, or the port configured with it. |

A Proxy_Listener also answers requests addressed to the proxy itself, which serves the root certificate (see [certificate-authority.md](certificate-authority.md)). A CONNECT request is answered with `200 Connection Established`, and the connection then goes through the same `route` function as a Transparent_Listener connection.

Planned settings (design: "Relay settings"). None exists in the code, so none is accepted today:

| Setting | Config_File key | Flag | Default |
|---|---|---|---|
| Proxy_Listener addresses | `relay.proxy_listen` | `--proxy-listen <ADDR>` | none, and `127.0.0.1:8080` when no listener of either kind is configured |
| Transparent_Listener addresses | `relay.transparent_listen` | `--transparent-listen <ADDR[=PORT]>` | none |
| Host allow list | `relay.allow_hosts` | `--allow-host <HOST>` | empty, which intercepts every host |
| Protocol detection wait | `relay.detect_wait_secs` | `--detect-wait-secs <SECS>` | 3 |
| Upstream CA file | `relay.upstream_ca_file` | `--upstream-ca-file <FILE>` | none |
| Upstream address override | `relay.upstream_addresses` | `--upstream-address <HOST=ADDR>` | none |
| Certificate path | `relay.cert_path` | `--cert-path <PATH>` | `/ca.pem` |
| Leaf certificate cache size | `relay.leaf_cache_entries` | `--leaf-cache-entries <N>` | 1024 |

The valid values are in the design. [configuration.md](configuration.md) lists the settings that exist.

## Normalized_Host

The Normalized_Host of a connection is its Target host, held as arbitrary bytes. It comes from untrusted client input, so it need not be valid UTF-8, valid text in any encoding, or non-empty. The rules that form it, in order:

1. The port is removed.
2. An IPv6 literal that arrived without brackets is wrapped in brackets.
3. One trailing `.` is removed.
4. The ASCII letters A to Z become lowercase. Every other byte, every non-ASCII byte included, stays as it is.

An IPv6 literal therefore always carries its brackets, whether the Target came from a CONNECT authority, a `Host` header, a server name, or a socket address: `[::1]`. The brackets tell every later reader that the value is an IPv6 literal before it parses it as one. The value is not rewritten to a canonical form, so `[::1]` and `[0:0:0:0:0:0:0:1]` are two different Normalized_Hosts. An IPv4 literal is dotted-decimal.

A Plain_DNS_Name is a Normalized_Host made only of non-empty dot-separated labels of lowercase ASCII letters, digits, and hyphens, at most 253 bytes. An IPv6 literal is not one. A Record stores the Normalized_Host as UTF-8 text when its bytes are valid UTF-8, and otherwise as labelled base64 (see [record-format.md](record-format.md)).

The type `NormalizedHost` is defined once, in `mitm-ports`, because the tap carries it and the Interceptor cannot depend on `mitm-record`. The definition is in the glossary and in the design section "Host and target types".

## Target identification and routing

The first bytes of a connection are classified without consuming them (design: "Protocol classification and the ClientHello"). Classification is pure and gives one of `Tls` (starts with `0x16 0x03`), `H2c` (the 24-byte HTTP/2 preface), `Http1` (a method token and a space), `NeedMore`, or `Unknown`.

| Entry | First bytes | Target | Action |
|---|---|---|---|
| CONNECT | none within the wait, or no known protocol | CONNECT Target | Tunnel, with a log entry |
| CONNECT | TLS | CONNECT Target | The Host_Filter decides |
| CONNECT | HTTP/1.x or cleartext HTTP/2 | CONNECT Target | The plaintext seam |
| Transparent | TLS with a server name | Server name | The Host_Filter decides |
| Transparent | TLS without a server name, malformed ClientHello, h2c, unknown, or silent | none | Close, with a log entry |
| Transparent | HTTP/1.x with a `Host` header | `Host` header | The plaintext seam |
| Transparent | HTTP/1.x without a `Host` header | none | Close, with a log entry |
| Proxy plain request | Origin form, or absolute form naming this listener | none | The certificate endpoint |
| Proxy plain request | Absolute form `http://` | URL authority, port 80 when absent | The plaintext seam |

A CONNECT needs an explicit port. A CONNECT whose authority has no port, an empty host, userinfo, or port 0 gets `400 Bad Request` and the connection closes.

The first request head of a proxy connection is read with the [HTTP/1.x parser](wire-parsing.md). The reader keeps the first `RequestHead`, ignores anomalies, stops at the end of the head, and never parses beyond it.

## Host filtering

The Host_Filter decides from the Target host alone, with no knowledge of the traffic.

- An empty allow list intercepts every host.
- Otherwise a host is intercepted when it equals an allow list entry, or ends with `.` and an entry. This is a suffix match on whole labels: `example.com` matches `example.com` and `api.example.com`, and does not match `badexample.com`.
- Every other host is tunneled.
- Entries are lowercased dot-separated labels of ASCII letters, digits, and hyphens, at most 253 bytes. A blank entry is ignored. An invalid entry is an invalid setting and exits with status 2 before any listener starts.
- A host that is empty, is an IPv6 literal, or holds bytes outside the label alphabet cannot match a valid entry.

A Tunnel relays bytes without terminating TLS or looking at the plaintext. The client sees the upstream server's own certificate. A tunnel opens no tap connection, so it can never produce a Record.

## TLS interception

For a connection that the Host_Filter intercepts, the pipeline runs these steps (design: "TLS interception"). Any failure closes both sides, writes one `warn` log entry, and opens no tap connection.

```mermaid
sequenceDiagram
    participant C as client
    participant I as Interceptor
    participant U as upstream server
    C->>I: ClientHello (read and kept, not answered)
    I->>U: connect, TLS handshake with the client's server name and ALPN list
    U-->>I: certificate chain, selected ALPN protocol
    I->>I: issue Leaf_Certificate with the upstream names
    I-->>C: handshake completes, ALPN protocol is the one U selected
    C->>I: encrypted request
    I->>U: same plaintext bytes, unchanged
    U-->>I: response
    I-->>C: same plaintext bytes, unchanged
```

- **The ClientHello is read and kept.** A copy goes to a `rustls` acceptor, only to extract the server name and the ALPN list. The same bytes are replayed later, for the client handshake or for a Tunnel. The client handshake starts only after the upstream handshake finished.
- **The upstream sees the client's parameters.** The connection offers the client's server name, or none when the client sent none (the certificate is then still verified against the Target host), and the client's ALPN list in the client's order. Session resumption is off.
- **Protocol mirroring.** The client is given exactly the ALPN_Protocol that the upstream server selected, so both sides speak the same protocol. The relay never translates between protocols and never pools connections: one client connection owns one Paired_Upstream_Connection.
- **Upstream verification.** The upstream certificate is verified with the operating system's trust store plus an optional configured CA file. No setting, flag, or environment variable turns verification off, and `cargo xtask check` is designed to enforce that with a source scan.
- **Leaf_Certificate.** The Leaf_Certificate copies the DNS and IP names of the verified upstream certificate, is valid for 90 days starting one hour before issuance, and is cached by upstream certificate with a bounded least-recently-used cache. It is signed by the root CA. See [certificate-authority.md](certificate-authority.md).
- **Upstream address.** The Target is resolved, or taken from the override setting for that host. If any resolved address is MITM_Logger's own listener, the connection closes with a log entry, so the proxy cannot loop into itself.

## The byte-exact relay and the tap

After both handshakes, each direction runs a loop that holds one chunk of at most 16 KiB:

```text
read a chunk -> stamp it with the clock reading -> write it to the peer -> offer it to the tap
```

The rules that make capture unable to disturb the relay (the contract, [relay-and-tap-contract.md](../.kiro/steering/project/relay-and-tap-contract.md), has the full list):

- The tap interface is declared in `mitm-ports`, so the Interceptor never depends on `mitm-capture`.
- Every tap method is synchronous and infallible. A tap hands the data to its own queue and returns. The relay has nothing to await and nothing to handle.
- A chunk is offered to the tap only after the write to the peer succeeded, in the order that direction's bytes were relayed.
- The tap is called through a guard that catches a panic and stops calling a tap that panicked.
- The relay never inspects the bytes and never branches on what the tap or the Capture_Engine reports.
- End of input on one side shuts down the write side of the other, and the other direction keeps running, so a client that half-closes still receives its response.

The tap's own memory is not bounded, which is the project's stated assumption: the host has enough memory and disk for the traffic it carries. Moving captured bytes to disk as fast as the disk accepts them is the job of the Capture_Engine and the spool.

A tap connection sees one `open`, any number of `chunk` calls per direction, at most one `end` per direction, and one `close`. The relay ships a tap that discards everything. The capture specs replace it.

## Plaintext connections

Plaintext HTTP proxying belongs to the http-capture spec. A plaintext connection can carry requests for several hosts, so relaying it to its first Target would deliver requests to the wrong server. The relay therefore hands the connection, with the identified Target and every byte already read, to a `PlaintextHandler`. The handler shipped with the relay spec answers `501 Not Implemented` with `Connection: close` for HTTP/1.x, closes a cleartext HTTP/2 connection, writes one log entry, and produces no Record.

## Failure rule

Every failure before the relay starts ends the same way: the client stream and any upstream stream are dropped, one `warn` log entry is written with the listener, the peer, the host when known, and the cause, and no tap connection is opened. The log entry holds no header value, no payload byte, and no key material, and peer-controlled strings go into structured fields only.

The relay adds no limit and no timeout beyond the protocol detection wait. The operating system and the peers end idle or stuck connections.

## Shutdown

The relay registers one Graceful_Shutdown hook. On the first SIGINT or SIGTERM the accept loops stop, each connection task closes its streams, each open tap connection receives `close(Shutdown)`, and the hook returns after every task has finished. The Capture_Engine's hook, registered later, runs after it. A second signal exits with status 130.
