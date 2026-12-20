# Design Document: MITM Logger Relay

## Overview

The relay spec delivers the connection pipeline with no capture attached. A client reaches MITM_Logger through a Proxy_Listener or a Transparent_Listener. The Interceptor identifies the Target, asks the Host_Filter whether to Tunnel or Intercept, and for an intercepted TLS connection pairs the client with one Paired_Upstream_Connection, mirrors the ALPN_Protocol the upstream server selected, verifies the upstream certificate, issues a Leaf_Certificate, and relays the decrypted bytes unchanged. A copy of each relayed chunk goes to a tap that a later spec attaches the Capture_Engine to. This spec ships a tap that discards everything.

The spec touches six crates:

1. `mitm-intercept` (Adapter) holds the pipeline: listeners, Target identification, protocol classification, the ClientHello reader, upstream TLS, client TLS, the relay, the tunnel, and the plaintext seam.
2. `mitm-ports` (Domain_Core) gains the tap interface, the `Target`, `NormalizedHost`, and `HostError` types (the one definition that `mitm-record` and the spool re-use), and three methods of the transport Port.
3. `mitm-policy` (Domain_Core) gains the Host_Filter.
4. `mitm-ca` (Adapter) gains Leaf_Certificate issuance with its cache, and the certificate retrieval responses.
5. `mitm-testkit` gains the extra `MemTransport` behavior and a recording tap.
6. `mitm-logger` (binary) gains the relay settings and wires the Interceptor into `run`.

Plaintext HTTP proxying belongs to the http-capture spec. This design carries plaintext connections as far as a seam (`PlaintextHandler`) and ships a handler that refuses them, as the Interpretations explain.

### Key decisions

| Decision | Choice | Reason |
|---|---|---|
| Pipeline generics | `Interceptor<T, C, K, P>` over `ProxyTransport`, `Clock`, `Tap`, and `PlaintextHandler`, used through generics, never `dyn` | Follows the Port rules of the foundation. The whole pipeline, TLS included, runs over `MemTransport` streams, so most tests open no socket. |
| TLS over Port streams | `tokio-rustls` over any `AsyncRead + AsyncWrite` stream the transport Port returns | TLS is a library concern, not a Port. Only sockets are a Port. |
| Reading the ClientHello | Read and keep the raw bytes ourselves, give a copy to `rustls::server::Acceptor` to extract the server name and ALPN list, and later replay the same bytes into a fresh `TlsAcceptor` handshake | The bytes stay intact for a Tunnel decision (Requirement 1 criterion 13), and the client handshake can start only after the upstream handshake (Requirement 3 criterion 1). `LazyConfigAcceptor` gives no way to get the stream back. |
| Offering the client's parameters upstream | A per-connection copy of one shared `ClientConfig`, with the client's ALPN list, `enable_sni` set by whether the client sent a server name, and resumption disabled | `enable_sni = false` sends no server name and still verifies against the Target host (Requirement 3 criteria 1 and 10). Disabled resumption makes every upstream handshake present a certificate chain to hash. |
| Upstream verification | `rustls-platform-verifier` through `Verifier::new_with_extra_roots`, with the upstream CA file as the extra roots | One code path for the operating system store and the configured anchors (Requirement 3 criteria 10 and 11). No setting turns verification off (criterion 14), and `cargo xtask check` gains a scan that holds this. |
| Crypto provider | `ring`, passed explicitly with `builder_with_provider`, never installed as the process default | Statically linked (Requirement 1 criterion 9 of the foundation), and the choice is visible in the code. |
| Tap | Two synchronous, infallible traits in `mitm-ports`, `Tap` and `TapConnection`, called after each successful write | The Interceptor cannot depend on `mitm-capture` (the capture spec builds on the relay), and a method that is not `async` cannot make the relay wait (Requirement 3 criteria 6 and 17). |
| Plaintext | A `PlaintextHandler` seam. The relay's own handler answers 501 and closes. | A plaintext connection may carry requests for several hosts, so relaying it to the first Target would deliver requests to the wrong server. The http-capture spec owns Target changes. |
| Leaf issuance | `LeafIssuer` in `mitm-ca`: one P-256 key and one certificate per upstream certificate, a `tokio::sync::OnceCell` per cache entry for single-flight, and an LRU order kept in a `BTreeMap` | Meets Requirement 4 criteria 2 to 4 with no dependency beyond those the foundation already allows. |
| Upstream certificate to Leaf_Certificate | The Leaf_Certificate copies the DNS and IP subject alternative names of the verified upstream end-entity certificate, and nothing else | Requirement 4 criterion 1. Names come from `x509-parser`, which `mitm-ca` already uses. |
| Half-close | A direction that reaches end of input shuts down the write side of its peer, and the other direction keeps running until it ends or fails | A client that half-closes after its request still receives the response, so the relay stays byte exact. |
| Timers | The protocol detection wait runs on `Clock::sleep`, so tests drive it with `FakeClock` | The Interceptor reads no clock except through the Port, though it is an Adapter. |
| No fuzz target | The new byte-level code is `classify`, the ClientHello reader, and the authority parser, all covered by `proptest` never-panics properties. `mitm-http1` is already fuzzed. | The `fuzz/` crate may depend only on Wire_Crates and `libfuzzer-sys`, and `mitm-intercept` is not a Wire_Crate. |

### Interpretations of the requirements

The requirements leave these points open. The design settles each one, and a change of mind starts in requirements.md under the spec-execution steering.

- **Plaintext connections (Requirement 1 criteria 6 and 9, and the introduction).** The introduction says plaintext HTTP proxying arrives with the http-capture spec, and criteria 6 and 9 point at its Requirement 2. The relay therefore classifies plaintext connections, identifies their Target, and hands them to a `PlaintextHandler`. The handler shipped with this spec writes `501 Not Implemented` with `Connection: close` for HTTP/1.x, closes a cleartext HTTP/2 connection, writes a log entry, and produces no Record. The http-capture spec replaces the handler and amends the seam if it needs more.
- **After a CONNECT, classification comes first, whatever the Host_Filter says (Requirements 1.4, 1.11, and 1.16).** The same `route` function serves a CONNECT connection and a Transparent_Listener connection, so a CONNECT response is followed by classification of the client's first bytes. A CONNECT to a host that the Host_Filter tunnels therefore waits for the first client byte, or for the detection wait, before it connects upstream, exactly as criterion 11 states for protocols in which the server speaks first. When the first bytes are a ClientHello and the Target is known and tunneled, the tunnel starts without waiting for the rest of the ClientHello.
- **CONNECT requires an explicit port (Requirement 1 criterion 4).** RFC 9110 section 9.3.6 defines the CONNECT target as `host ":" port`. A CONNECT whose authority has no port, an empty host, userinfo, or a port of 0 is a CONNECT without a valid authority, and gets a 400.
- **A request addressed "directly" to a Proxy_Listener (Requirement 5).** A request is direct when its request target is in origin form (it starts with "/"), or in absolute form with the `http` scheme and an authority that names one of MITM_Logger's own listener addresses (an IP literal that equals a bound Proxy_Listener address, or a local IP with a bound Proxy_Listener port). Browsers send the second form when a proxy is configured and the certificate URL uses the proxy's own address. Every other absolute-form request is a plaintext request.
- **Certificate paths ignore the query (Requirement 5 criteria 1, 2, and 4).** The request target is compared to the configured certificate path and to "/" after removal of any "?" and what follows.
- **The protocol detection wait (Requirement 1 criteria 10 and 11).** The wait covers the whole preamble: the first bytes and, for TLS, the rest of the ClientHello. After a CONNECT, expiry tunnels to the CONNECT Target with the bytes read so far. On a Transparent_Listener no Target host exists yet, so expiry closes the connection with a log entry (criterion 10 lists no timeout case, and this is the same outcome as for first bytes that match no known protocol). The wait does not cover the head of an HTTP/1.x request.
- **A malformed ClientHello.** First bytes that look like a TLS record but do not parse as a ClientHello "match no known protocol". After a CONNECT the connection is tunneled, and on a Transparent_Listener it is closed.
- **Closing after an error or end of input (Requirement 3 criterion 15).** "Until either side closes the connection, and then close the other side" is read as the half-close rule of the Key decisions table: end of input on one side ends that direction and shuts down the peer's write side, and an I/O error on either side ends both. The connection is fully closed when both directions are done.
- **`Capture_Time` and the tap.** The Interceptor stamps each chunk with `Clock::now()` read immediately after the read that produced it, and passes the stamp through the tap, because the glossary defines Capture_Time as the time the Interceptor observed the event.
- **The tap sees what was relayed.** The Interceptor offers a chunk to the tap after the write to the peer succeeded, so the Capture_Engine never records bytes the peer did not receive. The stamp is the read time, so a slow peer delays the offer and not the stamp.
- **No limits or timeouts beyond the detection wait.** Requirements 1 and 3 set none for a client that never completes a head, an upstream that never answers a handshake, or an idle relayed connection. The relay adds none, in line with the project's no-limit stance. The operating system and the peers end such connections.

### Assumptions

- A Transparent_Listener whose TLS ClientHello carries an IP literal as server name is treated like any other server name. Clients do not send IP literals as server names, and the Normalized_Host is whatever the client sent.
- The Normalized_Host of an IPv6 literal always carries its brackets (`[::1]`), whichever way the Target was obtained, and is not rewritten to a canonical form, so `[::1]` and `[0:0:0:0:0:0:0:1]` are two Normalized_Hosts. The brackets tell every later reader, including the ingest side, that the value is an IPv6 literal before it parses it as one. The spool spec derives the Host_Directory name from the bytes by escaping every byte outside `[a-z0-9.-]`, so the brackets and colons need no special case there.
- `NormalizedHost`, `HostError`, and `Target` are defined once, in `mitm-ports`, because the tap interface carries them and the Interceptor cannot depend on `mitm-record`. `mitm-record` depends on `mitm-ports` and re-exports `NormalizedHost`, so the spool and capture specs use that one definition and define no second host type. The type holds arbitrary bytes, so it accepts every host that either spec can produce, including a host that is empty or not UTF-8 (see "Host and target types").
- On Linux the operating system trust store is read once, when `UpstreamTls` is built at startup, because `rustls-platform-verifier` loads the roots in `Verifier::new_with_extra_roots`. A change to the store needs a restart there. The tasks confirm the behavior on macOS, where the verifier calls the Security framework.
- `Leaf_Certificate` validity is 90 days, starting one hour before issuance to tolerate clock skew on the client. This is at most 397 days as Requirement 4 criterion 1 requires, and a cached certificate is replaced one day before it expires.
- A host in an upstream address override is matched by its whole Normalized_Host, not by suffix.
- The relay settings are validated by `run` only. Other commands accept the flags and ignore them, so that a typo in a relay setting never blocks `ca fingerprint`.

### Amendments to completed specs

The foundation spec is complete. The relay needs these additive changes to it, which the relay tasks.md records as foundation amendments (spec-execution steering, "Specs That Are Expected to Evolve"). No criterion of a completed spec changes.

| Spec | Change | Reason |
|---|---|---|
| foundation, `mitm-ports` | `ProxyTransport` gains `resolve`, `connect_addr`, and `is_local_ip` | Requirement 1 criteria 14 and 15 need the resolved addresses before connecting. |
| foundation, `mitm-ports` | New `tap`, `target` modules and the `bytes` dependency | The Interceptor and the Capture_Engine meet only in `mitm-ports`. `target` is also the home of the `NormalizedHost` that `mitm-record` re-uses. The spool and relay specs may be built in either order, so the task that finds `target.rs` missing creates it from this design, and the other spec uses it as it is. The `xtask` change that lets `mitm-record` depend on `mitm-ports` is in the spool tasks. |
| foundation, `mitm-testkit` | `MemTransport` gains a host table, a local-address set, and a connection log. New `RecordingTap`. | Port doubles follow the Port (testing steering rule 3). |
| foundation, `mitm-ca` | New `leaf` and `endpoint` modules. `CaKey` gains a crate-private `into_key_pair`. The workspace `rcgen` entry needs its `x509-parser` feature for `Issuer::from_ca_cert_der`. | Requirement 4 and Requirement 5 of this spec. |
| foundation, `mitm-logger` | Relay settings in `Settings`, `ConfigFile`, and `cli`. `commands::run` binds, serves, and registers a shutdown hook. The `ca loaded` log entry gains `cert_url`. | Requirement 5 criterion 2 of the foundation spec. |
| foundation, `xtask` | A source scan that keeps certificate-verification bypasses out of every file except `upstream.rs` | Requirement 3 criterion 14 of this spec. |

## Architecture

```mermaid
flowchart TD
    BIN[mitm-logger binary<br/>relay settings, composition root, shutdown hook]
    subgraph Adapters
        INT[mitm-intercept<br/>Interceptor, TokioTransport]
        CA[mitm-ca<br/>LeafIssuer, CertEndpoint]
        FS[mitm-fs]
        CLK[mitm-clock]
    end
    subgraph Domain_Core
        PORTS[mitm-ports<br/>Clock, FileSystem, ProxyTransport,<br/>Tap, Target, NormalizedHost]
        POL[mitm-policy<br/>HostFilter]
        CAP[mitm-capture<br/>implements Tap, capture spec]
    end
    H1[mitm-http1<br/>Wire_Crate]
    TK[mitm-testkit<br/>MemTransport, RecordingTap]

    BIN --> INT
    BIN --> CA
    BIN --> FS
    BIN --> CLK
    BIN --> POL
    INT --> PORTS
    INT --> POL
    INT --> CA
    INT --> H1
    CA --> PORTS
    POL --> PORTS
    CAP --> PORTS
    TK --> PORTS
```

### Dependency rules

- `mitm-intercept` depends on `mitm-ports`, `mitm-policy`, `mitm-ca`, and `mitm-http1`. It does not depend on `mitm-capture`, `mitm-record`, `mitm-spool`, or `mitm-logger`. The capture spec implements `Tap` in `mitm-capture`, and the binary connects the two. This is the first edge between two Adapter crates (`mitm-intercept` to `mitm-ca`). `xtask` allows it, because `domain-layering` restricts only edges that leave the Domain_Core.
- `mitm-ports` stays free of first-party dependencies. It gains `bytes`, which the foundation already permits as a buffer crate. `mitm-record` (spool spec) depends on `mitm-ports` for `NormalizedHost`, and `mitm-capture` and `mitm-spool` reach the type through `mitm-record` or `mitm-ports`. None of these edges involves `mitm-intercept`, which still depends on none of `mitm-capture`, `mitm-record`, and `mitm-spool`.
- `mitm-policy` depends on `mitm-ports` only, and uses no `tokio` feature beyond what the Domain_Core crates enable.
- Only `mitm-intercept` enables the `net` feature of `tokio` for sockets (through `TokioTransport`), and only Adapters use `tokio::time`. The Interceptor still waits through `Clock::sleep`.
- `rustls`, `tokio-rustls`, and `rustls-platform-verifier` are direct dependencies of `mitm-intercept` only, under the TLS purpose of Requirement 2 criterion 3 of the foundation. `mitm-ca` adds no dependency.
- No new Denied_Crate can arrive through them. The tasks run `cargo tree` for each new dependency, as `dependency-policy.md` requires, and check the Apple and Linux targets, because `rustls-platform-verifier` links Security.framework on macOS. The link check of `ci.yml` allows paths under `/System/Library/`.

### Dependency additions

| Crate | Purpose (Requirement 2 criterion 3) | Where | Features |
|---|---|---|---|
| `rustls` 0.23 | TLS | `mitm-intercept` | `default-features = false`, `std`, `ring`, `tls12` |
| `tokio-rustls` 0.26 | TLS | `mitm-intercept` | `default-features = false`, `ring`, `tls12` |
| `rustls-platform-verifier` 0.7 | TLS | `mitm-intercept` | none |
| `bytes` (existing) | byte buffers | `mitm-ports`, `mitm-intercept` | none |
| `tokio` (existing) | runtime | `mitm-intercept` | `net`, `io-util`, `rt`, `macros`, `sync` |
| `tokio-util` (existing) | runtime | `mitm-intercept` | none (for `CancellationToken`) |
| `tracing` (existing) | logging | `mitm-intercept` | none |
| `proptest` (existing) | test tooling | `mitm-ports` dev-dependency, for `prop_host.rs` | none |

`rustls` 0.24 exists only as development releases at the time of writing, so the design targets the stable 0.23 line. The tasks pin versions in `[workspace.dependencies]` after checking `cargo tree`. Test code adds `rcgen` (certificate generation for a test PKI) and `tempfile` to `mitm-intercept` dev-dependencies, both already in the workspace table.

### Crate layout

```text
crates/mitm-ports/src/
  lib.rs                 Clock, FileSystem, ProxyTransport (+ resolve, connect_addr, is_local_ip)
  target.rs              NormalizedHost, Target, HostError, is_plain_dns_name (the one definition)
  tap.rs                 Tap, TapConnection, TapChunk, TapDirection, ConnectionInfo, TlsInfo,
                         ListenerKind, CloseCause, NullTap
crates/mitm-policy/src/
  lib.rs                 re-exports
  host_filter.rs         HostFilter, Decision, HostFilterError
crates/mitm-ca/src/
  leaf.rs                LeafIssuer, IssuedLeaf, LeafError, LeafStats
  endpoint.rs            CertEndpoint, EndpointResponse
crates/mitm-intercept/
  src/
    lib.rs               lint block, module declarations, re-exports
    config.rs            InterceptConfig, TransparentListener, UpstreamAddress
    transport.rs         TokioTransport, TokioListener
    authority.rs         parse_authority, parse_absolute_form (pure)
    classify.rs          Protocol, classify (pure)
    preamble.rs          Preamble, ClientHelloInfo (pure, wraps rustls Acceptor)
    head.rs              HeadReader: first request head through mitm-http1 (pure)
    response.rs          the fixed HTTP/1.1 responses (pure)
    stream.rs            Replay<S>: a stream that yields given bytes before its inner stream
    upstream.rs          UpstreamTls, connect_upstream (the only file that installs a verifier)
    downstream.rs        accept_client: server config from an IssuedLeaf, handshake over Replay
    relay.rs             pump, relay_tapped, tunnel
    pipeline.rs          route, serve_proxy_connection, serve_transparent_connection
    plaintext.rs         PlaintextHandler, PlaintextConnection, RejectPlaintext
    interceptor.rs       Interceptor, BoundInterceptor, serve, shutdown
    error.rs             StartupError, ConnectionError
  tests/
    support/mod.rs       TestPki, UpstreamServer, TestClient, scenario runner
    prop_*.rs, examples.rs, loopback.rs, conformance.rs   see Test locations
crates/mitm-logger/src/
  relay_settings.rs      RelaySettings, parsing of listener and override specs
```

### Relay settings

Each setting has a Config_File key under `[relay]`, a flag, a default, and a validation rule, as Requirement 5 criterion 2 of the foundation spec requires. A flag that is given at all replaces the whole list from the Config_File, through `config::resolve`. The flags are global, like the four foundation flags, so a bare `mitm-logger --proxy-listen 127.0.0.1:9000` runs `run`. Only `run` validates them.

| Setting | Config_File key | Flag | Default | Valid values |
|---|---|---|---|---|
| Proxy_Listener addresses | `relay.proxy_listen` (array of strings) | `--proxy-listen <ADDR>` (repeatable) | None. When no Proxy_Listener and no Transparent_Listener is configured, one Proxy_Listener opens on `127.0.0.1:8080`. | A socket address with a port from 1 to 65535. Every listener address of both kinds is distinct. |
| Transparent_Listener addresses | `relay.transparent_listen` (array of strings) | `--transparent-listen <ADDR[=PORT]>` (repeatable) | None | A socket address as above, optionally followed by `=` and the Target port, 1 to 65535. Without it the Target port is the listener's own port. |
| Host allow list | `relay.allow_hosts` (array of strings) | `--allow-host <HOST>` (repeatable) | Empty, which intercepts every host | Entries as Requirement 2 criterion 6 specifies. Blank entries are ignored. |
| Protocol detection wait | `relay.detect_wait_secs` (integer) | `--detect-wait-secs <SECS>` | 3 | An integer from 1 to 60 |
| Upstream CA file | `relay.upstream_ca_file` (string) | `--upstream-ca-file <FILE>` | None | An absolute path. The file is read at startup (Requirement 3 criterion 12). |
| Upstream address override | `relay.upstream_addresses` (table of host to address) | `--upstream-address <HOST=ADDR>` (repeatable) | None | `HOST` is a Plain_DNS_Name or an IP literal, once only. The key goes through `NormalizedHost::new`, so an IPv6 key is written `[::1]` and matches the bracketed Normalized_Host (an unbracketed `::1` is bracketed by the bracket rule). `ADDR` is `IP` or `IP:PORT` (`[IPv6]:PORT`). Without a port, the Target port is used. |
| Certificate path | `relay.cert_path` (string) | `--cert-path <PATH>` | `/ca.pem` | Starts with "/", is not "/", is at most 128 bytes, and holds only printable ASCII without space, "?", or "#" |
| Leaf certificate cache size | `relay.leaf_cache_entries` (integer) | `--leaf-cache-entries <N>` | 1024 | An integer from 1 to 100000 |

The bounds on the detection wait and the cache size are choices of this design, because the requirements fix only the 3 second default. A violation is reported as `invalid setting <setting> = "<value>": <reason>` and exits with status 2, before any CA load or listener start. The three failures that happen later map onto the existing exit statuses, with no new status:

| Failure | Exit status |
|---|---|
| A listener address cannot be bound (Requirement 1 criterion 2) | 1 |
| The upstream CA file cannot be read or has no PEM certificate (Requirement 3 criterion 12) | 1 |
| An allow list entry is invalid (Requirement 2 criterion 6) | 2, as an invalid setting |

```toml
[relay]
proxy_listen = ["127.0.0.1:8080"]
transparent_listen = ["0.0.0.0:443", "0.0.0.0:8443=443"]
allow_hosts = ["example.com", "api.internal.test"]
detect_wait_secs = 3
upstream_ca_file = "/etc/mitm-logger/upstream-ca.pem"
cert_path = "/ca.pem"
leaf_cache_entries = 1024

[relay.upstream_addresses]
"example.com" = "10.0.0.5:8443"
```

## Components and Interfaces

### mitm-ports additions

#### `ProxyTransport`

```rust
pub trait ProxyTransport: Send + Sync {
    type Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static;
    type Listener: TransportListener<Stream = Self::Stream>;

    fn bind(&self, addr: SocketAddr) -> impl Future<Output = io::Result<Self::Listener>> + Send;
    /// Unchanged: resolve `host` and connect to the first address that accepts.
    fn connect(&self, host: &str, port: u16) -> impl Future<Output = io::Result<Self::Stream>> + Send;

    /// Resolve `host` through the operating system resolver, in the order it returns.
    /// An IP literal resolves to itself with no lookup. An empty answer is `NotFound`.
    fn resolve(&self, host: &str, port: u16) -> impl Future<Output = io::Result<Vec<SocketAddr>>> + Send;
    /// Connect to one address. Fails with the connect error of that address.
    fn connect_addr(&self, addr: SocketAddr) -> impl Future<Output = io::Result<Self::Stream>> + Send;
    /// True when `ip` is an address of this host, including loopback and the unspecified address.
    fn is_local_ip(&self, ip: IpAddr) -> impl Future<Output = io::Result<bool>> + Send;
}
```

The Interceptor calls `resolve` and `connect_addr`, so that it sees the addresses before it connects (Requirement 1 criteria 14 and 15). `connect` stays for callers that need no check. `TokioTransport::resolve` uses `tokio::net::lookup_host`, `connect_addr` uses `TcpStream::connect` and sets `TCP_NODELAY` so that small chunks are not delayed (Requirement 3 criterion 7), and `is_local_ip` tries `UdpSocket::bind((ip, 0))`: success is true, `AddrNotAvailable` is false, and any other error is returned. An accepted stream also gets `TCP_NODELAY`.

#### Host and target types (`target.rs`)

```rust
/// The Target host after the normalization of the glossary, held as arbitrary bytes. It comes
/// from untrusted input (a Host header, a CONNECT authority, a server name, a URL), so it is
/// neither required to be UTF-8 nor to be non-empty. The one definition of the type:
/// `mitm-record` re-exports it and the spool carries it in every Record envelope.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NormalizedHost(bytes::Bytes);

impl NormalizedHost {
    /// The constructor for client input (the relay's side). `input` is the host as received,
    /// with or without a port. It cannot fail. It applies the four steps below, in order.
    pub fn new(input: &[u8]) -> Self;
    /// The lossless constructor for bytes that are already normalized (the spool's and the
    /// tests' side, for example when a decoder reads an Element's `host`). It takes any bytes,
    /// changes nothing, and cannot fail, so `NormalizedHost::from_normalized(h.as_bytes()) == h`
    /// for every `h`. It removes no port and no trailing ".", and adds no brackets, because a
    /// host built from "a.." is "a." and must survive a round trip.
    pub fn from_normalized(host: impl Into<bytes::Bytes>) -> Self;
    /// An IP address as a host. IPv4 is dotted-decimal. IPv6 is the standard text form of the
    /// address between brackets, with `%` and the decimal scope id when the scope id is not 0.
    pub fn from_ip(ip: IpAddr) -> Self;
    /// `from_ip` on the address of `addr`, dropping the port.
    pub fn from_socket_addr(addr: SocketAddr) -> Self;
    pub fn as_bytes(&self) -> &[u8];
    pub fn is_empty(&self) -> bool;
    /// The host as text, when its bytes are valid UTF-8.
    pub fn to_str(&self) -> Option<&str>;
    /// The host as a connect string, for the resolver: an IPv6 literal without its brackets.
    /// `None` when the bytes are not valid UTF-8.
    pub fn connect_host(&self) -> Option<&str>;
    /// The glossary's Plain_DNS_Name test, as `is_plain_dns_name(self.as_bytes())`.
    pub fn is_plain_dns_name(&self) -> bool;
    /// `Some` for an IPv4 dotted-decimal host, and for a bracketed host whose content, up to
    /// any "%", parses as an IPv6 address. A zone identifier makes the address parse without it.
    pub fn ip_literal(&self) -> Option<IpAddr>;
}

/// The glossary's Plain_DNS_Name test on raw bytes: one or more dot-separated non-empty labels
/// of `[a-z0-9-]`, at most 253 bytes in all. Free of the type so that the spool's
/// Host_Directory encoding can be tested on byte strings without building a host.
pub fn is_plain_dns_name(host: &[u8]) -> bool;

/// The one error of the host types: a Target needs a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError { Empty }

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Target {
    host: NormalizedHost,
    port: u16,
}

impl Target {
    /// The only constructor. It fails with `HostError::Empty` for an empty host, so every
    /// `Target` has a non-empty host. The fields are private so no code can build one without it.
    pub fn new(host: NormalizedHost, port: u16) -> Result<Self, HostError>;
    pub fn host(&self) -> &NormalizedHost;
    pub fn port(&self) -> u16;
}
```

`HostError` and the other error enums implement `Display` and `std::error::Error` by hand, as the foundation does. `NormalizedHost` implements `Display` as the bytes through `<[u8]>::escape_ascii`, so a log line never holds a raw control character or an invalid UTF-8 sequence.

The type holds bytes and enforces no content rule. These are the rules it follows, and the decisions behind them:

- **Normalization steps.** `new` applies them in this order, and each one reads the result of the one before:
  1. Remove the port (the port rule below).
  2. Wrap an unbracketed IPv6 literal in brackets (the bracket rule below).
  3. Remove one trailing "." if the value ends with one. A value that is only "." becomes empty, and "a.." becomes "a.".
  4. Convert the ASCII letters A to Z to a to z. Every other byte, including every byte of 0x80 or above, is left as it is. No IDNA conversion and no percent-decoding is done.
- **Port rule.** Let `input` be the received bytes.
  - If `input` starts with "[": find the first "]". When the bytes after it are empty, there is no port. When they are ":" followed by one to five ASCII digits, those bytes are the port and are removed. In every other case (no "]", or anything else after it), nothing is removed and the whole input is the host.
  - Otherwise: when `input` holds exactly one ":", and the bytes after it are one to five ASCII digits, those bytes and the ":" are removed. In every other case (no ":", two or more ":", or a ":" not followed by one to five digits) nothing is removed. A value with two or more ":" and no brackets is therefore never cut at a colon, because `2001:db8::1` and `::1:443` are addresses and not `host:port`.
  - The rule decides what is removed and never rejects. Whether a port is a number from 1 to 65535 is the business of `parse_authority`, which reads the port itself, as the next section shows.
- **Bracket rule.** After the port is removed, a value that has no "[" or "]" and holds two or more ":" is wrapped in "[" and "]" when the text before its first "%" parses as an IPv6 address (`std::net::Ipv6Addr`) and, when a "%" is present, at least one byte follows it. Any other value is kept as it is, so an unbracketed value that is not an IPv6 address, such as `a:b:c`, stays as received. A zone identifier is kept as received and is lowercased by step 4 like any other ASCII letters (`FE80::1%ETH0` becomes `[fe80::1%eth0]`). A value that already starts with "[" is never changed by this rule, and its content is not checked: `new` keeps `[abc]` as bytes, and `ip_literal` returns `None` for it. The authority parser is the only place that rejects a bracketed value that is not an IPv6 address (Requirement 1 criterion 5).
- **Where the brackets come from.** The CONNECT authority, the Host header, and an absolute-form URL arrive bracketed, and the bracket rule covers a client that omits them. `from_ip` and `from_socket_addr` add the brackets when the relay names a host from an address and not from received text, which is the case for an upstream address override key that is an IPv6 literal and for tests and log entries. No requirement takes the Target from a socket address today (Requirement 1 criteria 4 to 9 take it from the authority, the server name, or the Host header), so the Target never needs these constructors in production.
- **Empty host.** The type can hold the empty host, and the spool must carry it. `new` returns it for "", ".", and ":80". The relay does not accept it: `parse_authority` rejects an empty host, an empty Host header value, an empty server name, or a host that normalizes to empty counts as no Target host (Requirement 1 criterion 10), and `Target::new` returns `HostError::Empty`. The Host_Directory name of the empty host is `_`, which the spool design covers.
- **Non-UTF-8 host.** The type holds it. `to_str` and `connect_host` return `None` for it, and the relay treats a Target whose `connect_host` is `None` like a host that cannot be resolved: it closes the connection with a log entry. The spool stores it as labelled base64.
- **No maximum length.** A long host is a valid `NormalizedHost`, is never a Plain_DNS_Name above 253 bytes, and the spool fails its Batches when its Host_Directory name would exceed 255 bytes (Requirement 1 criterion 9 of the spool spec).
- **Plain_DNS_Name test.** `is_plain_dns_name` is kept as it was. It is false for the empty host and for every host with a bracket or a colon, and true for every IPv4 dotted-decimal literal.

How each side uses the type:

| Side | Constructor | Needs |
|---|---|---|
| Relay (`mitm-intercept`, `mitm-policy`) | `new` on the host that `parse_authority`, the Host header reader, and the server name reader cut out, then `Target::new` | Lowercasing, trailing "." removal, bracketing, the empty-host error of Requirement 1 of this spec, `connect_host` for resolving, `ip_literal` |
| Spool (`mitm-spool`) | None in production. A Record arrives with its host already built. Tests build hosts with `new` and `from_normalized`, and decode Elements with `from_normalized`. | `as_bytes` for the `host` key, `is_plain_dns_name` and the byte-level function for the Host_Directory name |
| Capture (`mitm-capture`, later specs) | Takes the host from `ConnectionInfo::target` and copies it into the Records of the Session | `Clone`, `Eq`, `Hash` for `BatchKey` |

#### The tap interface (`tap.rs`)

```rust
/// Direction of a relayed chunk. The Capture_Engine maps it to the direction of its parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TapDirection { ClientToServer, ServerToClient }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenerKind { Proxy, Transparent }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsInfo {
    /// The server name the client sent and the Interceptor offered upstream. None when none.
    pub server_name: Option<String>,
    /// The ALPN_Protocol the upstream server selected, which the client was given. None when none.
    pub alpn: Option<Vec<u8>>,
}

/// Everything the Capture_Engine needs to start a Session. `target` is the Normalized_Host and
/// port of the Target, and the Normalized_Host of the Session (Requirement 1 criterion 12 keeps
/// the CONNECT Target when the server name differs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionInfo {
    pub target: Target,
    pub client: SocketAddr,
    /// The address the Paired_Upstream_Connection connected to.
    pub upstream: SocketAddr,
    pub listener: ListenerKind,
    /// `Clock::now()` when the pairing was complete and relaying began.
    pub opened_at: SystemTime,
    /// None for a plaintext pairing, which the http-capture spec adds.
    pub tls: Option<TlsInfo>,
}

#[derive(Debug, Clone)]
pub struct TapChunk {
    pub direction: TapDirection,
    pub data: Bytes,
    /// `Clock::now()` read right after the read that produced `data`.
    pub at: SystemTime,
}

/// Why the relay of a connection ended. It carries no error text, which may name a peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseCause { Finished, ClientError, UpstreamError, Shutdown }

/// One per Interceptor. Called from many connection tasks.
pub trait Tap: Send + Sync + 'static {
    type Connection: TapConnection;
    /// Called once per Intercepted_TLS_Connection, after both handshakes completed.
    fn open(&self, info: ConnectionInfo) -> Self::Connection;
}

/// The Interceptor's side of one connection. Every method is synchronous, returns at once,
/// and cannot fail, so the relay cannot wait for it (Requirement 3 criteria 6 and 17).
/// An implementation hands the data to its own queue and returns. For one direction, calls
/// arrive in the order that direction's bytes were relayed. Between the two directions no order
/// holds (Requirement 3 criterion 16).
pub trait TapConnection: Send + Sync + 'static {
    fn chunk(&self, chunk: TapChunk);
    /// The direction's input reached end of input (the peer closed or half-closed).
    fn end(&self, direction: TapDirection, at: SystemTime);
    /// Called once, after the last `chunk` and `end`.
    fn close(&self, cause: CloseCause, at: SystemTime);
}

/// A tap that discards everything. The binary uses it until the capture spec attaches the
/// Capture_Engine.
#[derive(Debug, Clone, Copy, Default)]
pub struct NullTap;
```

The traits sit in `mitm-ports` because the Interceptor and the Capture_Engine must both see them and neither may depend on the other. They are the first Port-like traits whose implementor is a Domain_Core crate and whose caller is an Adapter. `hexagonal-ports-and-adapters.md` gains a rule for this direction. The Interceptor wraps each call in `std::panic::catch_unwind`. After a panic it stops calling that connection's tap and writes one log entry, so a faulty capture can neither stop nor corrupt the relay (Requirement 3 criterion 15).

### mitm-testkit additions

| Double | Behavior |
|---|---|
| `MemTransport::add_host(name, ips)` | Registers the answer of `resolve` for a DNS name. `resolve` returns an IP literal as itself, a registered name with each of its addresses, and `NotFound` for anything else. |
| `MemTransport::add_local_ip(ip)` | Adds an address to the local set. `is_local_ip` is true for loopback, the unspecified address, every address added here, and the IP of every live listener. |
| `MemTransport::connect_addr` | Same refusal and port rules as `connect`. Every call is appended to a connection log read by `connections()`, as `(SocketAddr, outcome)`, so a test sees which address an override chose. |
| `RecordingTap` | Implements `Tap`. Keeps every `ConnectionInfo`, `TapChunk`, `end`, and `close` per connection in memory with no limit, readable through `connections()`. `RecordingTap::panic_on_call(n)` panics on its nth call, to test Requirement 3 criterion 15. Clones share state. |
| `RecordingTap::stalled()` | Same recorder, documented as the stand-in for a Capture_Engine that never catches up: it holds data and does nothing else. |

### mitm-policy: the Host_Filter

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision { Intercept, Tunnel }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFilterError {
    /// The entry as written, after the removal of surrounding whitespace.
    pub entry: String,
    pub reason: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFilter { /* lowercase, validated, non-blank entries */ }

impl HostFilter {
    /// Blank entries are dropped. An entry that is not a dot-separated sequence of non-empty
    /// labels of ASCII letters, digits, and hyphens, with a total length of at most 253,
    /// returns the first such error (Requirement 2 criterion 6).
    pub fn new<I, S>(entries: I) -> Result<Self, HostFilterError>
    where I: IntoIterator<Item = S>, S: AsRef<str>;

    /// Decides from the host alone (Requirement 1 criterion 13).
    pub fn decide(&self, host: &NormalizedHost) -> Decision;
}
```

`decide` returns `Intercept` when the list is empty. Otherwise it returns `Intercept` when `host == entry` or `host` ends with `"." + entry` for some entry, and `Tunnel` when none matches. The entries and the host are both lowercase, so the comparison is a byte comparison, and the host may hold any bytes. A host that is an IPv6 literal, is empty, or holds bytes outside the label alphabet cannot match a valid entry, because an entry holds only letters, digits, hyphens, and dots. The settings code calls `HostFilter::new` during validation, so an invalid entry exits with status 2 before any listener starts.

### mitm-ca additions

```rust
/// A name copied from the upstream certificate.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LeafName { Dns(String), Ip(IpAddr) }

/// A Leaf_Certificate with its key. `Debug` prints neither the key nor the certificate.
pub struct IssuedLeaf {
    pub cert_der: Vec<u8>,
    /// PKCS#8 DER of the leaf private key, for `rustls`. Never logged.
    pub key_pkcs8_der: LeafKey,
    pub names: Vec<LeafName>,
    pub not_before: SystemTime,
    pub not_after: SystemTime,
}

#[derive(Debug)]
pub enum LeafError {
    UpstreamCertUnparsable(String),
    /// The upstream certificate carries no DNS or IP name.
    NoNames,
    Generate(String),
    Sign(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LeafStats { pub issued: u64, pub hits: u64, pub evictions: u64, pub len: usize }

pub struct LeafIssuer<C: Clock> { /* issuer, clock, cache */ }

impl<C: Clock> LeafIssuer<C> {
    /// Consumes the CA key. Builds the rcgen `Issuer` once with `Issuer::from_ca_cert_der`.
    pub fn new(ca: LoadedCa, clock: Arc<C>, capacity: NonZeroUsize) -> Result<Self, LeafError>;
    /// The Leaf_Certificate for the upstream end-entity certificate `upstream_der`.
    pub async fn leaf_for(&self, upstream_der: &[u8]) -> Result<Arc<IssuedLeaf>, LeafError>;
    pub fn stats(&self) -> LeafStats;
}
```

`LeafKey` wraps the PKCS#8 bytes, prints `LeafKey(<redacted>)`, and has no `Display`, like the existing `CaKey`. It exposes the bytes through `expose()` for `rustls` only. The foundation's `Secret` lives in the binary crate and `mitm-ca` cannot use it, so `LeafKey` keeps the dependency direction.

#### Issuance and cache

`leaf_for` follows these steps:

1. Hash `upstream_der` with SHA-256. The hash is the cache key (Requirement 4 criterion 2).
2. Under one `std::sync::Mutex`, look the key up. A hit takes the entry's `Arc<OnceCell<Arc<IssuedLeaf>>>` and moves the key to the most recently used position. A miss inserts a new empty cell, and when the cache is at its limit evicts the least recently used key first (Requirement 4 criterion 4). The lock is held for the map and order updates only.
3. Outside the lock, `cell.get_or_try_init` runs the issuance. Every connection that asks for the same uncached key waits on the same cell, so one certificate is issued and returned to all of them (criterion 3). A failed issuance leaves the cell empty, and the next caller tries again.
4. A cached leaf whose `not_after` is within one day of `clock.now()` is dropped from the cache and replaced by a new issuance, once. Time comes from the Clock Port, so a `FakeClock` test moves it.

The issuance reads the verified upstream certificate with `x509-parser`, collects every `DNSName` and every `IPAddress` of its subject alternative name extension (wildcards unchanged, other name types ignored), and returns `NoNames` when none exists. It then generates an ECDSA P-256 key pair, and builds `CertificateParams` with these fields:

| Field | Value |
|---|---|
| Subject | `O=MITM Logger`, `CN=MITM Logger Leaf` (the names live in the extension only, and the common name has a 64 byte limit) |
| Subject alternative names | The collected names, in upstream order, and no other name |
| Basic constraints | Not a CA |
| Key usage | `digitalSignature` |
| Extended key usage | `serverAuth` |
| Serial | 16 random bytes with the top bit cleared, derived as in the foundation's `generate_ca` |
| Validity | `not_before = now - 1 hour`, `not_after = not_before + 90 days` |
| Authority key identifier | Present, from the CA key |

The certificate is signed with `CertificateParams::signed_by(&leaf_key, &issuer)` (rcgen 0.14). Requirement 4 criterion 1 asks that a client accepts the Leaf_Certificate for exactly the names it would accept for the upstream certificate, including when it decides whether to reuse a connection for another host name. Copying the whole name set is what delivers this.

#### Certificate retrieval responses

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    /// Set on 405.
    pub allow: Option<&'static str>,
}

pub struct CertEndpoint { /* PEM, fingerprint, cert path */ }

impl CertEndpoint {
    /// Takes the certificate and fingerprint only. It never sees the key.
    pub fn new(ca: &LoadedCa, cert_path: &str) -> Self;
    pub fn cert_path(&self) -> &str;
    pub fn respond(&self, method: &[u8], target: &[u8]) -> EndpointResponse;
}
```

`respond` strips any "?" and what follows from `target`, then answers:

| Method | Path | Status | Body |
|---|---|---|---|
| GET | the configured certificate path | 200, `application/x-pem-file` | `export_pem` of the CA certificate: exactly one PEM block |
| GET | "/" | 200, `text/plain; charset=utf-8` | The certificate path and the CA_Fingerprint, rendered through the one `CaFingerprint` `Display`, one per line |
| anything but GET | any | 405 with `Allow: GET` | A fixed sentence with no certificate data |
| GET | anything else | 404 | A fixed sentence with no certificate data |

The Interceptor writes these as HTTP/1.1 responses with `Content-Length` and `Connection: close`, and closes the connection afterwards. A request that has a body is not read further. `CertEndpoint` and `LeafIssuer` are different values built from one `LoadedCa`: the binary builds the endpoint from a reference first, then gives the CA to the issuer.

### mitm-intercept

#### Types

```rust
pub struct InterceptConfig {
    pub proxy_listeners: Vec<SocketAddr>,
    pub transparent_listeners: Vec<TransparentListener>,
    pub detect_wait: Duration,
    pub upstream_addresses: HashMap<NormalizedHost, UpstreamAddress>,
}

pub struct TransparentListener { pub addr: SocketAddr, pub target_port: Option<u16> }
pub struct UpstreamAddress { pub ip: IpAddr, pub port: Option<u16> }

/// The parts the composition root provides.
pub struct Parts<T, C, K, P> {
    pub transport: T,
    pub clock: Arc<C>,
    pub tap: K,
    pub plaintext: P,
    pub filter: HostFilter,
    pub leaf: LeafIssuer<C>,
    pub endpoint: CertEndpoint,
    pub upstream: UpstreamTls,
    pub config: InterceptConfig,
}

pub struct Interceptor<T: ProxyTransport, C: Clock, K: Tap, P: PlaintextHandler<T::Stream>> { /* Arc of shared state */ }

impl<T, C, K, P> Interceptor<T, C, K, P> {
    pub fn new(parts: Parts<T, C, K, P>) -> Self;
    /// Binds every configured listener. Any failure is `StartupError::Bind` naming the address,
    /// and no connection has been accepted (Requirement 1 criterion 2).
    pub async fn bind(self) -> Result<BoundInterceptor<T, C, K, P>, StartupError>;
}

impl<T, C, K, P> BoundInterceptor<T, C, K, P> {
    /// The bound addresses, with the kind of each, for the startup log entry.
    pub fn listeners(&self) -> &[BoundListener];
    /// Accepts until `stop` is cancelled, then stops accepting, tells each connection task to
    /// close, and returns when every task has finished.
    pub async fn serve(self, stop: CancellationToken);
}

pub struct BoundListener { pub kind: ListenerKind, pub addr: SocketAddr, pub target_port: Option<u16> }
```

`UpstreamTls` is built once at startup:

```rust
pub struct UpstreamTls { /* Arc<rustls::ClientConfig> */ }

impl UpstreamTls {
    /// Reads `ca_file` through the filesystem Port when given. A file that cannot be read, or that
    /// holds no PEM certificate, is `StartupError::UpstreamCa` naming the file (Requirement 3
    /// criterion 12).
    pub async fn load<F: FileSystem>(fs: &F, ca_file: Option<&Path>) -> Result<Self, StartupError>;
    /// The same from certificates already in memory, for tests.
    pub fn new(extra_roots: Vec<CertificateDer<'static>>) -> Result<Self, StartupError>;
}
```

It builds `Verifier::new_with_extra_roots(roots, provider.clone())` and a `ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions()`, installs the verifier through `dangerous().with_custom_certificate_verifier`, and sets `resumption = Resumption::disabled()`. The `dangerous()` call is how `rustls-platform-verifier` installs itself (`BuilderVerifierExt::with_platform_verifier` makes the same call). It is a verifier that checks the chain and the name, not a bypass. It appears in `upstream.rs` and nowhere else.

#### The connection pipeline

```mermaid
flowchart TD
    A[accept on Proxy_Listener] --> B[HeadReader: first request head]
    B -->|parse error or bad CONNECT authority| E400[400 and close, no Record]
    B -->|CONNECT, valid authority| C200[answer 200 with no body]
    B -->|origin form, or absolute form naming this listener| EP[CertEndpoint response and close]
    B -->|absolute form, other host| PL[PlaintextHandler, Target from the URL]
    C200 --> R
    T[accept on Transparent_Listener] --> R[route: read preamble within the detection wait, classify]
    R -->|TLS and Host_Filter tunnels, Target known| TUN[Tunnel]
    R -->|TLS, ClientHello complete| H{Target host known?}
    H -->|from CONNECT| D{Host_Filter}
    H -->|from server name, none| X[close and log, no Record]
    H -->|from server name| D
    D -->|Tunnel| TUN
    D -->|Intercept| I[intercept: resolve, connect, upstream handshake,<br/>issue Leaf_Certificate, client handshake, open tap, relay]
    R -->|HTTP/1.x or h2c, Target known| PL
    R -->|HTTP/1.x on Transparent_Listener| HH[HeadReader: Host header]
    HH -->|Host present| PL
    HH -->|no Host| X
    R -->|h2c, unknown, or silent on Transparent_Listener| X
    R -->|unknown or silent after CONNECT| TUN
```

One function, `route`, takes the stream, the bytes already read, the listener kind, the peer address, and `Option<Target>`. The CONNECT path calls it with the CONNECT Target, and the Transparent_Listener path calls it with `None`. Everything after the Target is known is therefore the same code, which is what Requirement 1 criterion 16 asks for. Two differences remain and both come from the requirements: the unknown-protocol outcome (criterion 10 closes, criterion 11 tunnels), and the source of the Target.

The decision table of `route`:

| Entry | First bytes | Target | Action |
|---|---|---|---|
| CONNECT | none within the wait, or no known protocol | CONNECT Target | Tunnel, log entry naming the host and the cause (criterion 11) |
| CONNECT | TLS | CONNECT Target | The Host_Filter decides. Tunnel starts at once with the bytes read. Intercept waits for the whole ClientHello, and tunnels if it is malformed or the wait expires. |
| CONNECT | HTTP/1.x or cleartext HTTP/2 | CONNECT Target | `PlaintextHandler` |
| Transparent | TLS with a server name | Server name, listener port | The Host_Filter decides, as above |
| Transparent | TLS without a server name, malformed ClientHello, h2c, unknown, or silent | none | Close, log entry naming the listener and the cause (criterion 10) |
| Transparent | HTTP/1.x with a Host header | Host header, listener port | `PlaintextHandler` |
| Transparent | HTTP/1.x without a Host header | none | Close, log entry (criterion 10) |
| Proxy plain request | Origin form, or absolute form naming this listener | none | `CertEndpoint` |
| Proxy plain request | Absolute form `http://` | URL authority, port 80 when absent | `PlaintextHandler` |
| Proxy | Anything else that is not a valid HTTP/1.x head or CONNECT authority | none | 400 and close |

#### Target identification

`authority.rs` holds the pure parsing. `parse_authority(bytes) -> Result<Authority, AuthorityError>` accepts `host`, `host:port`, `[v6]`, and `[v6]:port`, where `host` is one or more bytes from RFC 3986 `reg-name` (unreserved, percent-encoded, and sub-delims), and rejects an empty host, userinfo (`@`), a port that is not 1 to 65535, and a bracketed literal that is not an IPv6 address. `parse_authority` cuts the port off itself, with the colon structure of the authority forms it accepts (the text after the last ":" outside brackets, or after "]:"), and reads the port as a number. Because `reg-name` has no ":", an unbracketed host with a colon is an error there and is never reinterpreted. The host that remains goes through `NormalizedHost::new`, which finds no port in it. `parse_absolute_form` accepts the `http` scheme only (case-insensitive) and returns the authority and the path. For a CONNECT the port is required, for an absolute-form request it defaults to 80, for a Host header the port is read and ignored (Requirement 1 criterion 9 takes the port from the listener), and for a server name the whole value is the host.

`head.rs` wraps `mitm_http1::Parser`. `HeadReader::push(bytes)` feeds the `ClientToServer` direction and returns `NeedMore`, `Head(FirstHead)`, or `Invalid`. A `FirstHead` holds the method, the request target, the Host header values, and the number of bytes the head used (`head.offset + head.raw.len()`), so that the bytes after the head are known exactly. It ignores `Anomaly` events and keeps the first `RequestHead`. A parser `Error` before the head is `Invalid`. The reader stops feeding the parser at the first head and drops it, so nothing past the head is parsed. The head size is not limited, as the parser contract requires, and the parser fails at the first byte that is not HTTP.

#### Protocol classification and the ClientHello

`classify(bytes) -> Classification` is pure:

| Result | Condition |
|---|---|
| `Tls` | The bytes start with `0x16 0x03` |
| `H2c` | The bytes start with the 24 bytes `PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n` |
| `Http1` | One to 32 RFC 9110 `tchar` bytes followed by SP, and the bytes are not a proper prefix of the HTTP/2 preface |
| `NeedMore` | The bytes are a proper prefix of one of the three (a lone `0x16`, or `PRI`, or only token bytes so far) |
| `Unknown` | Anything else, or more than 32 token bytes without SP |

`Preamble` holds the bytes read so far in a `BytesMut` and the classification. `Preamble::push(bytes)` appends them and returns `NeedMore`, `Tls(ClientHelloInfo)`, `Http1`, `H2c`, or `Unknown`. When the classification is `Tls`, it feeds the new bytes to a `rustls::server::Acceptor` with `read_tls` and calls `accept()` until the Acceptor yields `Accepted`. `Accepted::client_hello()` gives `server_name()` and `alpn()`, which `Preamble` copies into `ClientHelloInfo { server_name: Option<String>, alpn: Vec<Vec<u8>> }`, keeping the ALPN list in the client's order. An Acceptor error makes the result `Unknown`. `Preamble::into_bytes()` returns the exact bytes read, which is what the tunnel and the client handshake replay. The Acceptor is a parser here and never completes a handshake.

`Replay<S>` is a stream whose reads return the replay bytes first and then the inner stream's data, and whose writes go to the inner stream. The client handshake is `TlsAcceptor::from(server_config).accept(Replay::new(preamble_bytes, client_stream))`, so rustls reads the same ClientHello again from the start.

#### Host selection and tunneling

`route` asks `HostFilter::decide` with the Target host only. A Tunnel, whether chosen by the filter or forced by criterion 11:

1. Resolves the Target (or the override) and runs the self-address check below.
2. Connects with `connect_addr`, and on failure closes the client with a log entry.
3. Writes the preamble bytes to the upstream, then relays both directions with `tokio::io::copy_bidirectional`, which propagates end of input as a shutdown of the peer's write side.
4. Never opens a tap connection, so no Record can exist for it (Requirement 2 criteria 4 and 5), and never reads the TLS plaintext, so the client sees the upstream server's own certificate.

#### Upstream address selection

`resolve_upstream(target)` returns the addresses to try. When `upstream_addresses` holds the Target's Normalized_Host, the result is the single address `(ip, port.unwrap_or(target.port))`. Otherwise it is `transport.resolve(connect_host, target.port)`, where `connect_host` is `target.host.connect_host()`, and a `None` there (a host that is not UTF-8) closes the connection with a log entry like a failed resolution. The Target, the server name offered, the certificate verification, and the Normalized_Host never change (Requirement 1 criterion 14).

The self-address check follows. An address `a` is the proxy itself when `a.port()` equals the port of a bound listener `l`, and either `a.ip() == l.ip()`, or `l.ip()` is unspecified and `transport.is_local_ip(a.ip())` is true. If any resolved address is the proxy itself, the connection is closed with a log entry naming the host and stating that it resolves to MITM_Logger itself (Requirement 1 criterion 15). The check covers Tunnels and Paired_Upstream_Connections, and the override address as well.

#### TLS interception

For an intercepted connection with a `ClientHelloInfo` the pipeline runs these steps. Any failure goes to the failure rule below.

1. Resolve the upstream and run the self-address check. Connect with `connect_addr`, trying each address in order until one accepts.
2. Build the upstream offer. When the client sent a server name, `server_name` is that name and `enable_sni` is true. When it sent none, `server_name` is the Target host (a DNS name or an IP literal) and `enable_sni` is false, so the upstream sees no server name and the certificate is still verified against the Target host (Requirement 3 criteria 1 and 10). The ALPN list is the client's list in the same order, or empty.
3. Handshake with `TlsConnector::from(config).connect(server_name, upstream_stream)`. A rustls certificate error inside the returned `io::Error` is a `UpstreamVerify` failure, and the log entry names it (Requirement 3 criterion 13). Any other error is `UpstreamHandshake`.
4. Take `peer_certificates()[0]` and `alpn_protocol()` from the completed connection.
5. `leaf.leaf_for(end_entity_der)`. A `LeafError` is `LeafIssue` (Requirement 4 criterion 5).
6. Build a `ServerConfig` with the same provider, no client authentication, the single Leaf_Certificate, `alpn_protocols` set to the one selected protocol or empty, `send_tls13_tickets = 0`, and no session storage. The selected protocol is one the client offered, so rustls selects it.
7. Complete the client handshake over `Replay` with `TlsAcceptor::accept` (Requirement 3 criterion 2). A failure is `ClientHandshake`.
8. Log the selected protocol when it is not `http/1.1`, `http/1.0`, or `h2` (Requirement 3 criterion 8). Call `tap.open` with a `ConnectionInfo` whose `tls.alpn` is the selected protocol, even when it is unknown, because Requirement 3 criterion 8 makes the Capture_Engine the component that produces no Record for it.
9. Relay.

The client never receives the upstream's session, so no resumption crosses the proxy, and each client connection owns exactly one upstream connection (Requirement 3 criterion 3). The relay starts no protocol translation: the bytes of both streams pass as they are.

The failure rule has one shape. On any failure in steps 1 to 7 the pipeline drops the upstream stream, drops the client stream, writes one `warn` log entry with the host, the listener, and the cause, and never calls `tap.open`. A server that accepts a client handshake and then fails is not special: once `tap.open` was called, the relay ends with `tap.close`.

#### The relay and the tap

`relay_tapped(client, upstream, tap_connection, clock, stop)` splits each TLS stream with `tokio::io::split` and runs two `pump` futures with `tokio::join!` under `tokio::select!` on `stop`:

```rust
async fn pump<R, W, K>(
    mut reader: R,
    mut writer: W,
    direction: TapDirection,
    tap: &TapGuard<K>,
    clock: &C,
) -> Result<(), io::Error> {
    let mut buf = BytesMut::with_capacity(RELAY_CHUNK_BYTES);
    loop {
        buf.reserve(RELAY_CHUNK_BYTES);
        let n = reader.read_buf(&mut buf).await?;
        let at = clock.now();
        if n == 0 {
            writer.shutdown().await.ok();
            tap.end(direction, at);
            return Ok(());
        }
        let data = buf.split().freeze();
        writer.write_all(&data).await?;
        tap.chunk(TapChunk { direction, data, at });
    }
}
```

`RELAY_CHUNK_BYTES` is 16 KiB, one TLS record. The pump holds one chunk at a time, so relay memory is bounded whatever the peer does, and `tap.chunk` takes the `Bytes` that was just written, with no copy. The tap call is synchronous, so it cannot delay the next read. The tap's own memory is unbounded by contract, which is the stated assumption of Requirement 3 criterion 17. `TapGuard` wraps `catch_unwind` and the "tap is dead" flag.

When a pump returns an error, the other pump is dropped, both streams close, and the tap receives `close(ClientError)` or `close(UpstreamError)` according to the side whose read or write failed. When both pumps return `Ok`, the tap receives `close(Finished)`. A cancelled `stop` drops both pumps and closes with `Shutdown`. The relay never inspects the bytes, never branches on whether the tap parsed them, and has no code path from a tap to a socket.

#### The plaintext seam

```rust
pub enum PlaintextProtocol { Http1, H2c }

pub struct PlaintextConnection<S> {
    pub stream: S,
    /// Every byte already read from the client, in order, including the request head.
    pub prefix: Bytes,
    pub target: Target,
    pub protocol: PlaintextProtocol,
    pub listener: ListenerKind,
    pub client: SocketAddr,
}

pub trait PlaintextHandler<S>: Send + Sync + 'static {
    fn handle(&self, connection: PlaintextConnection<S>) -> impl Future<Output = ()> + Send;
}

/// The handler of this spec.
pub struct RejectPlaintext;
```

`RejectPlaintext` writes `HTTP/1.1 501 Not Implemented` with `Connection: close` and a one-line text body for `Http1`, closes an `H2c` connection, writes one `info` log entry naming the host, and produces no Record. The http-capture spec supplies a handler that opens the upstream connection and relays, and amends this seam if the handler needs services of the Interceptor.

#### Startup and shutdown

`BoundInterceptor::serve` runs one accept loop per listener on a `JoinSet`. Each accepted stream spawns a connection task with a child of the `stop` token. An accept error is logged at `warn` and followed by `clock.sleep(100 ms)`, so a descriptor shortage cannot spin. When `stop` is cancelled the loops end, each connection task closes its streams (a pump in progress is dropped, and its tap connection gets `close(Shutdown)`), and `serve` returns after every task has finished.

The foundation's `Shutdown` supplies the token: `run_hooks` cancels it, and the relay registers one hook named "relay" that awaits the `serve` join handle. The Capture_Engine hook that ends Sessions registers after it and runs after it, so every tap connection is closed before Sessions end. A second signal drops the hook and exits with status 130, as the foundation specifies.

### mitm-logger changes

`commands::run` follows this order, and `main` still validates before it loads a CA:

1. Validate the settings, including the relay settings and `HostFilter::new` (exit 2 on failure).
2. Install logging, then `load_ca`.
3. `UpstreamTls::load` (exit 1 on failure), `CertEndpoint::new`, then `LeafIssuer::new`, which consumes the CA key.
4. Build the Interceptor with `NullTap` and `RejectPlaintext`, and call `bind` (exit 1 on failure, naming the address).
5. Write the startup entry (Requirement 5 criterion 3): `info!(ca_fingerprint = %fp, ca_path = %dir, cert_url = %url, "ca loaded")`, with `url` formed as `http://<first bound Proxy_Listener address><cert_path>`. With no Proxy_Listener the entry has no `cert_url` field. One `info` entry per listener follows.
6. Spawn `serve`, register the "relay" hook, and wait for a signal.

## Data Models

### ConnectionInfo and the tap events

`ConnectionInfo`, `TapChunk`, `TlsInfo`, and `CloseCause` are the types of the tap interface above. A connection produces this event sequence: one `open`, any number of `chunk` calls per direction in relay order, at most one `end` per direction, and one `close`. A tunnel, a refused connection, and a failed pairing produce no event.

### Fixed responses

| Case | Response |
|---|---|
| CONNECT accepted | `HTTP/1.1 200 Connection Established\r\n\r\n` |
| 400 | `HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n` |
| Plaintext refused | `HTTP/1.1 501 Not Implemented\r\nConnection: close\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: N\r\n\r\n` and a one-line body |
| Certificate and root path | `HTTP/1.1 <status> <reason>\r\nContent-Type: ...\r\nContent-Length: N\r\nConnection: close\r\n\r\n<body>` from `EndpointResponse`. The PEM response adds `Content-Disposition: attachment; filename="mitm-logger-ca.pem"`. |

### Log entries

Every entry has a level, a UTC timestamp, and named fields, and carries no header value, no payload, and no key material (Requirement 5 criterion 5 of the foundation). Peer-controlled strings (host, server name, ALPN) are structured fields, which the JSON format escapes and the text format quotes.

| Event | Level | Fields |
|---|---|---|
| Listener bound | `info` | `kind`, `addr`, `target_port` |
| CA loaded and certificate URL | `info` | `ca_fingerprint`, `ca_path`, `cert_url` |
| Connection closed with no Record (criteria 1.5, 1.10, 1.15, 3.9, 4.5) | `warn` | `listener`, `peer`, `host` when known, `cause` |
| Tunnel started because of the detection wait or an unknown protocol (1.11) | `info` | `host`, `cause` |
| Plaintext refused | `info` | `host`, `listener` |
| Unknown ALPN_Protocol selected (3.8) | `info` | `host`, `alpn` |
| Tap panicked | `error` | `host` |
| Accept error | `warn` | `listener`, `error` |

## Correctness Properties

*A property is a characteristic or behavior that should hold true across all valid executions of a system-essentially, a formal statement about what the system should do. Properties serve as the bridge between human-readable specifications and machine-verifiable correctness guarantees.*

### Reflection on redundant properties

The prework found these overlaps, and each is merged into one property:

- Requirement 2 criteria 1 to 3 are one decision rule over hosts and allow lists (Property 1).
- Requirement 3 criteria 4, 5, and 16, and Requirement 1 criteria 13 and 16, are all statements that bytes and tap copies equal what was sent, through a tunnel or a TLS relay, from either listener kind (Property 8).
- Requirement 3 criteria 6, 15, and 17 all say that a misbehaving tap changes nothing the peers see (Property 9).
- Requirement 3 criteria 9 and 13, Requirement 4 criterion 5, and Requirement 1 criteria 5, 10, and 15 all end with both sides closed, a log entry, and no tap connection (Property 11).
- Requirement 4 criteria 2, 3, and 4 are one model of the cache (Property 13).
- Requirement 5 criteria 1, 2, and 4 are one function from method and target to a response (Property 14).

Criteria that no property covers are verified by example, integration, or `xtask` checks, as the coverage table shows.

### Property 1: The Host_Filter decides by host suffix

*For any* Normalized_Host and any list of valid allow list entries (with blank entries mixed in), `decide` returns `Intercept` when the list has no non-blank entry, and otherwise returns `Intercept` exactly when the host equals an entry or ends with "." followed by an entry, compared case-insensitively, and `Tunnel` in every other case. The decision depends on the host and the list only.

**Validates: Requirements 2.1, 2.2, 2.3, 1.13**

### Property 2: Allow list entries are validated as dot-separated labels

*For any* string, `HostFilter::new` accepts it as an entry exactly when, after removal of surrounding whitespace, it is blank or is a dot-separated sequence of non-empty labels of ASCII letters, digits, and hyphens with a total length of at most 253. Otherwise the error names the trimmed entry.

**Validates: Requirements 2.6**

### Property 3: Authorities round-trip and normalize

*For any* valid host (DNS name, IPv4 literal, or bracketed IPv6 literal) and any port from 1 to 65535, parsing the authority `host:port` returns the Normalized_Host with the port removed, one trailing "." removed, and ASCII letters lowercased, and the same port. Parsing the authority without the port returns the host and no port. For any absolute-form `http://` target, the Target port is 80 when the authority names none. For any input that is not a valid authority (empty host, userinfo, a colon in an unbracketed host, a port outside 1 to 65535, a bad bracketed literal, or a CONNECT authority without a port), the parser returns an error, and a CONNECT pipeline answers 400.

*For any* byte string (not only valid UTF-8, and including the empty string), `NormalizedHost::new` returns a host and never fails or panics. That host holds no ASCII uppercase letter. For any host text `h` that is a DNS name, an IPv4 literal, or a bracketed IPv6 literal, and any port from 1 to 65535, `new` of `h:port` equals `new` of `h`. For any IPv6 address text, with or without a zone identifier and with or without brackets, `new` returns the bracketed form, with the zone identifier lowercased and otherwise as received. For any byte string with two or more ":" and no "[" or "]" that is not an IPv6 address (with or without a zone), `new` removes no port and adds no bracket. For any `IpAddr` or `SocketAddr`, `from_ip` and `from_socket_addr` give a host that is bracketed exactly when the address is IPv6, and whose `ip_literal` is that address when it has no scope id. For every byte string `b`, `NormalizedHost::from_normalized(b).as_bytes() == b`, and for every host `h`, `from_normalized(h.as_bytes()) == h`. `h.is_plain_dns_name()` equals the glossary's Plain_DNS_Name test on `h.as_bytes()`, which is false for every empty host and every bracketed IPv6 literal and true for every IPv4 dotted-decimal literal. For any host `h`, `Target::new(h, port)` fails exactly when `h` is empty.

**Validates: Requirements 1.4, 1.5, 1.6, 1.9**

### Property 4: Classification is total, split independent, and prefix-safe

*For any* byte string, `classify` returns one result without panicking. For any byte string that starts a real TLS record, the HTTP/2 preface, or an HTTP/1.x request line, and any way of delivering it in slices, the result of the accumulated bytes is the same as for the whole string once enough bytes are present, and `NeedMore` appears only while the bytes are a proper prefix of a known protocol.

**Validates: Requirements 1.7**

### Property 5: The ClientHello reader preserves bytes, server name, and ALPN order

*For any* optional server name and any list of ALPN protocol identifiers (including none), a ClientHello generated by a `rustls` client with those values, and any split of its bytes into slices, `Preamble` reports `Tls` with exactly that server name and that ALPN list in the same order, and `into_bytes` returns exactly the bytes pushed.

**Validates: Requirements 1.7, 1.8, 3.1, 1.13**

### Property 6: Target derivation depends on the entry, not on the listener behavior after it

*For any* listener kind, listener port, optional configured Target port, and Target source, the Target is: the CONNECT authority for a CONNECT; the Normalized_Host of the server name with the configured Target port, or the listener's own port, for TLS on a Transparent_Listener; and the Normalized_Host of the Host header with the same port rule for HTTP/1.x on a Transparent_Listener. A Host header port is ignored. When the server name differs from the CONNECT host, the Target and the Normalized_Host stay the CONNECT ones.

**Validates: Requirements 1.4, 1.8, 1.9, 1.12**

### Property 7: Upstream addresses come from the override or the resolver, and never the proxy itself

*For any* upstream address override map, resolver table, Target, and set of bound listener addresses, the address connected is the override (with the Target port when it names none) when the Target host has one, and the first resolved address otherwise, and the server name offered, the name verified, and the Normalized_Host do not change. When any address that would be connected is a bound listener address, or a local address on a wildcard listener's port, the connection closes with a log entry and no tap connection opens.

**Validates: Requirements 1.14, 1.15**

### Property 8: The relay and the tunnel are byte exact, and the tap sees the same bytes

*For any* two byte sequences (client to server and server to client), any slicing of each side's writes, any order of half-closes, and each of the paths tunnel, TLS interception from a Proxy_Listener (CONNECT), and TLS interception from a Transparent_Listener, each peer receives exactly the bytes the other sent, in order, including the bytes read for classification. For the intercepted paths, the concatenation of the tap chunks of each direction equals the bytes relayed in that direction, the tap events of one direction are in relay order, and every tap `end` and the one `close` follow the last chunk of their direction. For the tunnel, no tap connection opens.

**Validates: Requirements 1.13, 1.16, 2.4, 2.5, 3.4, 3.5, 3.16**

### Property 9: A misbehaving tap never changes the relay

*For any* byte sequences as in Property 8 and any tap behavior (a recorder that never drains, a tap that panics on its nth call for any n, or no tap), the bytes each peer receives are identical to the bytes received with no tap, and the relay ends the same way.

**Validates: Requirements 3.6, 3.15, 3.17**

### Property 10: ALPN and server name are mirrored

*For any* client server name (or none), any client ALPN list in any order (including protocols other than `h2`, `http/1.1`, and `http/1.0`), and any upstream protocol preference list, the upstream handshake sees exactly the client's server name (none when absent, with verification against the Target host) and exactly the client's ALPN list in the client's order, the client handshake completes with exactly the protocol the upstream selected (none when the upstream selected none), the tap's `ConnectionInfo` carries that protocol, and the bytes relay unchanged when the protocol is unknown.

**Validates: Requirements 3.1, 3.2, 3.8, 1.12**

### Property 11: A failure before the relay closes both sides and opens no tap

*For any* listener kind and any failure stage (no Target host, invalid CONNECT authority, self-address, resolution failure, upstream connect failure, upstream handshake failure, upstream certificate verification failure, Leaf_Certificate issuance failure, client handshake failure), the client stream and any upstream stream end up closed, the tap records no connection, exactly one log entry names the cause (and the verification failure for a verification stage), and other connections are unaffected.

**Validates: Requirements 1.5, 1.10, 1.15, 3.9, 3.13, 4.5**

### Property 12: A Leaf_Certificate carries exactly the upstream names and is valid for them

*For any* set of DNS names (wildcards included) and IP addresses in an upstream certificate and any issuance time, the issued Leaf_Certificate has the same set of DNS and IP names, is a server-authentication certificate signed by the CA, is valid at the issuance time, and has a validity period of at most 397 days. An independent verifier that trusts the CA accepts it for every name in the set and rejects it for a name outside the set.

**Validates: Requirements 4.1**

### Property 13: The leaf cache issues once per upstream certificate, is bounded, and evicts least recently used

*For any* capacity from 1 to 16 and any sequence of requests drawn from a set of upstream certificates, including concurrent requests for one certificate, the number of issuances for a certificate between two evictions of it is at most one while it is valid, concurrent requests for an uncached certificate share one issuance, the cache never holds more entries than the capacity, and the entry evicted is the least recently used one, as a simple model of an LRU list predicts. A certificate within one day of its expiry is reissued.

**Validates: Requirements 4.2, 4.3, 4.4**

### Property 14: Certificate endpoint responses follow the method and path

*For any* method and request target, the response is 200 with exactly one PEM certificate block that decodes to the CA certificate for GET of the configured certificate path, 200 with text that holds the certificate path and the CA_Fingerprint for GET of "/", 405 for any other method, and 404 for any other path. A query string never changes the result. No response contains private key material, and an error response contains no certificate data.

**Validates: Requirements 5.1, 5.2, 5.4**

### Property 15: Relay settings resolve by precedence and validate by rule

*For any* combination of present or absent flag and Config_File values for each relay setting, the effective value is the flag value, otherwise the Config_File value, otherwise the default, and a list flag replaces the whole file list. For any listener specification, formatting and parsing it returns the same value. For any value outside the valid values of a setting, validation returns an error that names the setting and the value. When neither listener list has an entry, exactly one Proxy_Listener on `127.0.0.1:8080` results, and otherwise no default listener is added.

**Validates: Requirements 1.1, 1.2, 2.6**

## Error Handling

| Condition | Detection | Result |
|---|---|---|
| Listener cannot be bound | `Interceptor::bind` | Error naming the address and the cause on standard error, nothing accepted, exit 1 |
| Invalid relay setting or allow list entry | `Settings` validation, `HostFilter::new` | `invalid setting <setting> = "<value>": <reason>`, exit 2, before any CA load or listener |
| Upstream CA file unreadable or without a PEM certificate | `UpstreamTls::load` | Error naming the file, exit 1, no listener opened |
| Request on a Proxy_Listener is not a valid HTTP/1.x head | `HeadReader` | 400, close, no tap connection |
| CONNECT with no valid authority or no port | `parse_authority` | 400, close |
| Transparent connection with no Target host (ClientHello without server name, malformed ClientHello, HTTP/1.x without Host, h2c, unknown, or silent past the wait) | `route` | Close, `warn` entry with listener and cause |
| After CONNECT: silent past the wait, unknown protocol, or malformed ClientHello | `route` | Tunnel to the CONNECT Target, `info` entry with host and cause |
| Resolved address is the proxy itself | self-address check | Close, `warn` entry stating that the host resolves to MITM_Logger itself |
| Resolution or connect failure for a Tunnel or a pairing | `resolve`, `connect_addr` | Close the client, `warn` entry with host and cause |
| Upstream handshake failure | `TlsConnector::connect` | Close both, `warn` entry with host and cause |
| Upstream certificate verification failure | rustls certificate error in the handshake error | As above, and the entry names the verification failure |
| Leaf_Certificate issuance failure | `LeafError` | Close both, `warn` entry naming the host, other connections continue |
| Client handshake failure | `TlsAcceptor::accept` | Close both, `warn` entry with host and cause |
| Upstream selects an ALPN_Protocol other than `http/1.1`, `http/1.0`, `h2` | Step 8 of TLS interception | Relay as usual, `info` entry with host and protocol, the tap sees the protocol in `ConnectionInfo` |
| Read or write error during the relay | `pump` | Both directions end, both streams close, `tap.close` with `ClientError` or `UpstreamError`, one `info` entry |
| End of input from one side | `pump` | The peer's write side shuts down, the other direction continues |
| Tap panics | `catch_unwind` in `TapGuard` | No further tap calls for that connection, `error` entry, the relay continues |
| Plaintext connection | `RejectPlaintext` | 501 and close for HTTP/1.x, close for h2c, `info` entry, no tap connection |
| Direct request with a method or path the endpoint does not serve | `CertEndpoint::respond` | 405 or 404 with no certificate data, close |
| Accept error | accept loop | `warn` entry, 100 ms `Clock::sleep`, continue |
| Shutdown signal | `stop` token | Stop accepting, close connections, `tap.close(Shutdown)`, return from `serve` |

No error value carries a header value, a payload byte, or key material. Errors from `rustls` are logged as their `Display` text, which names the failed check and never the key.

## Testing Strategy

### Approach

- **Property-based tests** use `proptest`, at a minimum of 100 cases per property unless the case builds keys or runs handshakes. Properties 1 to 4 and 14 and 15 run 256 cases. Properties 8 and 9 run 128 cases on the tunnel path and 32 cases on the TLS paths, which do real handshakes. Properties 5, 6, 7, 10, 11, 12, and 13 run 32 to 64 cases each, with the count stated in the test. Each test carries a doc comment `Feature: mitm-logger-relay, Property N: <title>` and the `**Validates: Requirements ...**` line. Generators produce valid shapes directly (a host strategy, a SAN set strategy, a list of ALPN identifiers), never filtering arbitrary strings afterward, as `testing-with-port-doubles.md` requires.
- **The scenario runner** (`tests/support/mod.rs`) builds a `MemTransport`, a `FakeClock`, a `RecordingTap`, a test PKI, and a test upstream server (`rustls` over `DuplexStream`, with a scripted byte exchange), starts an `Interceptor` on a listener, and connects a test client through a Proxy_Listener (CONNECT) or a Transparent_Listener. The model that generates a scenario (host, SAN set, ALPN lists, byte sequences, slicing, close order) is also the oracle for the expected peer bytes, tap bytes, and upstream observations. No second proxy implementation serves as an oracle.
- **The test PKI** (`TestPki`) holds an upstream CA made with `rcgen`, which the Interceptor trusts through `UpstreamTls::new`, and the MITM CA made with `init_ca` and `load_ca` on `MemFs` and `FakeClock`, which the test client trusts. Property 12 verifies the Leaf_Certificate with a `rustls` `WebPkiServerVerifier` built in the test, and not with `mitm-ca` code.
- **Example tests** (`tests/examples.rs`) cover the enumerated cases: the four no-Target causes (1.10), the CONNECT silence and unknown-protocol tunnels driven by `FakeClock::advance` (1.11), the direct certificate requests including the absolute-form request to the proxy's own address (5.1, 5.2), the 501 for plaintext, one upstream connection per client connection (3.3), `MemTransport` bind conflicts (1.2), a tunneled connection that opens no tap connection (2.5), and the upstream CA file read through `MemFs`, including an injected read failure (3.12). Unit tests beside the code cover each pure module (`authority`, `classify`, `preamble`, `head`, `response`, `stream`) and `HostFilter`.
- **Conformance tests** (`tests/conformance.rs`) replay hand-written wire bytes from the standards: the HTTP/2 connection preface of RFC 9113 section 3.4, a CONNECT request of RFC 9110 section 9.3.6, absolute-form and origin-form request lines of RFC 9112 section 3.2, and TLS 1.2 and TLS 1.3 ClientHello records with server name (RFC 6066 section 3) and ALPN (RFC 7301 section 3.1) extensions, written out byte by byte with the expected fields. No third-party HTTP library produced or checks them.
- **Integration tests on real sockets** (`tests/loopback.rs`) use `TokioTransport` on `127.0.0.1:0` and a `rustls` upstream server on a second loopback port. They cover Requirement 6 criteria 1 to 3, the 1 second delivery bound of Requirement 3 criterion 7 with `tokio::time::timeout`, upstream verification with and without the upstream CA file (3.10, 3.11), a stalled tap on a multi-megabyte transfer (3.17), and the server-speaks-first tunnel after CONNECT (1.11). Tests never use a fixed port, and every await has a timeout.
- **Binary tests** (`crates/mitm-logger/tests/relay_startup.rs`) start the compiled binary against a temporary CA, as `testing-with-port-doubles.md` describes, and check an occupied listener port (exit 1, error names the address), an invalid allow list entry (exit 2), a missing upstream CA file (exit 1), the startup log entry with the CA_Fingerprint and certificate URL (Requirement 5.3), and a raw TCP GET of the certificate path against the running proxy.
- **The xtask scan** gains one rule, `no-unverified-tls`: no Workspace source file other than `crates/mitm-intercept/src/upstream.rs` names `dangerous()`, `with_custom_certificate_verifier`, `danger::`, or `dangerous_configuration`. `upstream.rs` is reviewed by hand for the one verifier it installs. Requirement 3 criterion 14 is also covered by the absence of any setting in the settings table.
- **No fuzz target** (see Key decisions). The never-panics property of `classify`, `Preamble`, and `parse_authority` runs on arbitrary bytes.

### Requirements coverage

| Criteria | Verified by |
|---|---|
| 1.1 | Property 15, and the binary test that starts with no listener setting |
| 1.2 | Example (`MemTransport` `AddrInUse`) and the binary test |
| 1.3 | Example: a Proxy_Listener answers 400 to the h2c preface and to a TLS ClientHello, and asks for no credentials |
| 1.4 | Properties 3 and 6, and `loopback.rs` (Requirement 6 criterion 3) |
| 1.5 | Properties 3 and 11 |
| 1.6 | Property 3, and an example that the `PlaintextHandler` gets Target port 80 |
| 1.7 | Properties 4 and 5 |
| 1.8 | Properties 5 and 6 |
| 1.9 | Property 6, and an example with a Host header on a Transparent_Listener |
| 1.10 | Examples for the four causes, and Property 11 |
| 1.11 | Examples with `FakeClock` for silence and for an unknown protocol, and the server-speaks-first loopback test |
| 1.12 | Properties 6 and 10 |
| 1.13 | Properties 1, 5, and 8 |
| 1.14, 1.15 | Property 7, and Property 11 for the close |
| 1.16 | Property 8, and `loopback.rs` (Requirement 6 criterion 3) |
| 2.1, 2.2, 2.3 | Property 1 |
| 2.4 | `loopback.rs` (Requirement 6 criterion 2) and Property 8 |
| 2.5 | Example: `RecordingTap` holds no connection after a tunnel |
| 2.6 | Properties 2 and 15, and the binary test |
| 3.1, 3.2 | Property 10 |
| 3.3 | Example: the `MemTransport` connection log shows one connect per client connection |
| 3.4, 3.5, 3.16 | Property 8 |
| 3.6, 3.15, 3.17 | Property 9, and the stalled-tap loopback test |
| 3.7 | `loopback.rs` with a 1 second timeout |
| 3.8 | Property 10 and an example for the log entry |
| 3.9, 3.13 | Property 11 |
| 3.10, 3.11 | `loopback.rs` and an example with the upstream CA file on `MemFs` |
| 3.12 | Example with `MemFs` and the binary test |
| 3.14 | The `no-unverified-tls` xtask rule, and the settings table |
| 4.1 | Property 12 |
| 4.2, 4.3, 4.4 | Property 13 |
| 4.5 | Property 11 |
| 5.1, 5.2, 5.4 | Property 14, and the raw GET in the binary test |
| 5.3 | The binary test |
| 5.5 | Example: `RecordingTap` holds no connection after a direct request |
| 6.1, 6.2, 6.3 | `loopback.rs`, as the next table lists |
| 6.4 | `.github/workflows/ci.yml` |

### Test locations

| Test | File |
|---|---|
| Properties 1 and 2 | `crates/mitm-policy/tests/prop_host_filter.rs` |
| Property 3 | `crates/mitm-intercept/tests/prop_authority.rs` (authorities), `crates/mitm-ports/tests/prop_host.rs` (`NormalizedHost`) |
| Property 4 | `crates/mitm-intercept/tests/prop_classify.rs` |
| Property 5 | `crates/mitm-intercept/tests/prop_client_hello.rs` |
| Properties 6, 7, and 11 | `crates/mitm-intercept/tests/prop_routing.rs` |
| Properties 8 and 9 | `crates/mitm-intercept/tests/prop_relay_exact.rs`, `prop_tap_isolation.rs` |
| Property 10 | `crates/mitm-intercept/tests/prop_alpn_mirror.rs` |
| Properties 12 and 13 | `crates/mitm-ca/tests/prop_leaf_names.rs`, `prop_leaf_cache.rs` |
| Property 14 | `crates/mitm-ca/tests/prop_endpoint.rs` |
| Property 15 | `crates/mitm-logger/src/relay_settings_props.rs` |
| Scenario runner, `TestPki`, test upstream | `crates/mitm-intercept/tests/support/mod.rs`, with unit tests run by `support_unit.rs` |
| Examples | `crates/mitm-intercept/tests/examples.rs` |
| Conformance vectors | `crates/mitm-intercept/tests/conformance.rs`, `tests/vectors/` |
| Requirement 6 criterion 1: HTTP/1.0, HTTP/1.1, and arbitrary bytes over each ALPN outcome | `crates/mitm-intercept/tests/loopback.rs::relay_is_byte_exact_for_each_alpn_outcome` |
| Requirement 6 criterion 2: client trust and the tunnel certificate | `crates/mitm-intercept/tests/loopback.rs::client_trusting_the_ca_sees_no_error_and_tunnel_shows_upstream_certificate` |
| Requirement 6 criterion 3: CONNECT and Transparent_Listener | `crates/mitm-intercept/tests/loopback.rs::proxy_and_transparent_listeners_relay_the_same_bytes` |
| Listener, allow list, upstream CA file, and startup behavior of the binary | `crates/mitm-logger/tests/relay_startup.rs` |
| `no-unverified-tls` | `xtask/src/scan.rs` and `cargo xtask check` in CI |
| Double self-tests for the `MemTransport` additions and `RecordingTap` | `crates/mitm-testkit/tests/doubles.rs` |

### Steering to write or update

Requirement 6 criteria 1 and 2 of the foundation spec call for steering when a design.md completes. These are written with this design.

| Document | Category | Content |
|---|---|---|
| `relay-and-tap-contract.md` (new) | `project/` | The rules this design commits to: the tap is synchronous and infallible and is offered chunks after the write, the relay never branches on capture, a Tunnel never opens a tap, no setting or code outside `upstream.rs` weakens upstream verification, the failure rule (close both sides, log, no tap), the logging field rules, and the plaintext seam. |
| `hexagonal-ports-and-adapters.md` | `practices/` | A rule for an inbound trait that an Adapter calls and the Domain_Core implements: it lives in the Ports crate, because the Adapter cannot depend on the domain crate. |
| `testing-with-port-doubles.md` | `practices/` | A section on testing over `MemTransport` with TLS, the scenario runner pattern with the generating model as oracle, loopback integration test rules (port 0, a timeout on every await, no fixed port), and a recording double for an inbound trait. |
| `ca-and-configuration.md`, `crate-map.md`, `glossary.md` | `project/` | The tasks update the settings table, the crate map notes, and, if the tap warrants it, the Port definition, in the commits that build them. |
