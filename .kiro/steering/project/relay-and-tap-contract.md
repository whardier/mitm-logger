---
title: Relay and Tap Contract
description: "States the rules of the Interceptor's connection pipeline: byte-exact relay, the tap that capture attaches to, the failure rule, upstream verification, and the plaintext seam"
category: project
tags:
inclusion: fileMatch
fileMatchPattern: "crates/mitm-intercept/**,crates/mitm-ports/**,crates/mitm-ca/src/leaf.rs,crates/mitm-ca/src/endpoint.rs,.kiro/specs/mitm-logger-relay/**"
applicableTo:
version: 1.0.0
---

## Core Principle

**The relay moves bytes and never depends on what is done with them.** Capture is a copy that leaves through one synchronous, infallible call, so a slow, broken, or absent Capture_Engine can change what is recorded and can never change what a peer receives. Every failure before the relay starts ends the same way: both sides closed, one log entry, no tap connection, no Record.

This document is written against the relay spec's design (`.kiro/specs/mitm-logger-relay/design.md`). It is updated in the same change as any later spec (`http-capture`, `ws-sse`, `http2`) that finds the contract wrong or incomplete, together with the matching fix to the relay, per the amendment rule of `spec-execution.md`.

## RULES

You MUST follow these rules when you write or change the Interceptor, the tap interface, or the pieces of `mitm-ca` and `mitm-policy` that it uses:

1. You MUST declare the tap interface (`Tap`, `TapConnection`) in `mitm-ports`, and MUST NOT make `mitm-intercept` depend on `mitm-capture`, `mitm-record`, or `mitm-spool`. The Capture_Engine implements the tap, and the binary connects the two.
1. You MUST make every `TapConnection` method synchronous, infallible, and non-blocking. A tap implementation hands data to its own queue and returns. You MUST NOT add an `async` method, a `Result` return, or a bounded channel with back-pressure to the tap.
1. You MUST offer a chunk to the tap only after the write of that chunk to the peer succeeded, stamped with the `Clock::now()` read right after the read that produced it, and in the order that direction's bytes were relayed. No order holds between the two directions.
1. You MUST call the tap only through `TapGuard`, which wraps each call in `std::panic::catch_unwind` and stops calling a tap that panicked. No code path may go from a tap to a socket, and the relay MUST NOT branch on anything the tap or the Capture_Engine reports.
1. You MUST NOT open a tap connection for a Tunnel, for a connection that failed before the relay began, for a request answered by `CertEndpoint`, or for a plaintext connection that `RejectPlaintext` refused.
1. You MUST open the tap connection only after both TLS handshakes completed, and MUST close it with exactly one `close` call after the last `chunk` and `end`.
1. You MUST hold one chunk (at most `RELAY_CHUNK_BYTES`) per direction in the relay path. Memory that the tap holds is the tap's concern, and the relay MUST NOT bound it, drop from it, or wait for it.
1. You MUST propagate end of input as a shutdown of the peer's write side, and MUST keep the other direction running until it ends or an I/O error ends both.
1. You MUST keep the Interceptor generic over the Ports (`ProxyTransport`, `Clock`) and wait only through `Clock::sleep`. You MUST NOT name `tokio::time` in `mitm-intercept` outside `transport.rs`.
1. You MUST install a certificate verifier in `crates/mitm-intercept/src/upstream.rs` only, and it MUST be the platform verifier with the configured extra roots. No setting, flag, environment variable, or feature MAY disable upstream certificate verification, and no other file MAY name `dangerous()`, `with_custom_certificate_verifier`, or `danger::`. `cargo xtask check` enforces this with the `no-unverified-tls` rule.
1. You MUST open exactly one Paired_Upstream_Connection per client connection, offering the client's server name (none when it sent none, with `enable_sni = false` and verification against the Target host) and the client's ALPN list in order, with session resumption disabled. You MUST give the client exactly the ALPN_Protocol the upstream selected.
1. You MUST read a ClientHello into a buffer that you keep, pass a copy to the `rustls` `Acceptor` to read the server name and the ALPN list, and replay the same bytes for the client handshake and for a Tunnel. You MUST NOT complete a handshake with the client before the upstream handshake completed.
1. You MUST decide Tunnel or Intercept from the Target host alone, through `HostFilter::decide`.
1. You MUST end every failure before the relay with the failure rule: drop the client stream and any upstream stream, write one `warn` log entry with `listener`, `peer`, `host` when known, and `cause`, and open no tap connection.
1. You MUST NOT log a header value, a payload byte, key material, or a certificate private key. Peer-controlled strings (host, server name, ALPN) go into structured fields only, never into the log message text.
1. You MUST route every plaintext connection through `PlaintextHandler` with the identified Target and every byte already read. The relay's own handler refuses it. A plaintext connection MUST NOT be relayed to its first Target by the Interceptor, because one connection can carry requests for several hosts.
1. You MUST call `route` for a CONNECT connection and for a Transparent_Listener connection alike, so that everything after the Target is known is one code path.
1. You MUST add a setting of the relay to `Settings`, `ConfigFile`, and the `cli` flags together, with its default and validation, and add it to the table of `ca-and-configuration.md` in the same change, as `ca-and-configuration.md` requires.

## Why the Tap Is Synchronous

An `async` tap method would let a Capture_Engine that is behind make the relay wait, and a `Result` would give the relay a reason to branch on capture. Requirement 3 criteria 6, 15, and 17 of the relay spec ask for neither. The contract therefore removes the capability instead of promising not to use it, as the Passive_Parser contract does for parsers: there is nothing for the relay to await and nothing for it to handle.

The cost is that the tap's memory is unbounded, which Requirement 3 criterion 17 states as an assumption of the project (the host has enough memory and disk for the traffic it carries). A Capture_Engine that wants a limit applies it after the data left the relay path, for example by moving queued data to disk.

## Enforcement in This Repository

- Nothing in `cargo xtask check` holds rule 1, because `domain-layering` restricts only edges that leave the Domain_Core. Review holds it, with `cargo tree -p mitm-intercept`.
- `no-unverified-tls` (`xtask/src/scan.rs`) holds rule 10.
- `domain-source-scan` covers `mitm-ports` and `mitm-policy` as Domain_Core crates, so neither names `tokio::net` or `tokio::time`.
- Property 8 and Property 9 of the relay design test rules 2 to 8 through `RecordingTap`, a tap that panics on its nth call, and a tap that never drains.
- Property 11 tests rule 14 for each failure stage.

## Before and After

### Offering a chunk to the tap

```rust
// Before: the relay waits for capture, so a slow Capture_Engine slows the connection.
tap_sender.send(chunk).await?;
writer.write_all(&chunk.data).await?;

// After (crates/mitm-intercept/src/relay.rs): write first, then a synchronous offer.
writer.write_all(&data).await?;
tap.chunk(TapChunk { direction, data, at });
```

### Reading the ClientHello

```rust
// Before: the acceptor consumes the bytes, so a Tunnel decision cannot replay them.
let start = LazyConfigAcceptor::new(Acceptor::default(), client_stream).await?;
let sni = start.client_hello().server_name();

// After (crates/mitm-intercept/src/preamble.rs): the bytes stay in the buffer, rustls reads a copy.
preamble.push(&read_bytes);
// Tunnel: upstream.write_all(&preamble.into_bytes()).await?;
// Intercept: TlsAcceptor::from(config).accept(Replay::new(preamble.into_bytes(), client_stream))
```

### Upstream verification

```rust
// Before: a setting switches verification off for a lab upstream.
if settings.insecure_upstream {
    builder.dangerous().with_custom_certificate_verifier(Arc::new(NoVerifier))
}

// After (crates/mitm-intercept/src/upstream.rs): the platform verifier, plus configured anchors.
let verifier = Verifier::new_with_extra_roots(extra_roots, provider.clone())?;
```

### A failure before the relay

```rust
// Before: a failed client handshake leaves the upstream open and the tap connection recorded.
let tap_connection = tap.open(info);
let client = acceptor.accept(client_stream).await?;

// After (crates/mitm-intercept/src/pipeline.rs): the tap opens after both handshakes.
let client = acceptor.accept(Replay::new(bytes, client_stream)).await.map_err(client_failed)?;
let tap_connection = tap.open(info);
```

## What This Prevents

- **Capture slowing or breaking the relay.** The tap has no way to wait, fail, or push back.
- **Records of bytes a peer never received.** The offer follows the write.
- **A proxy that weakens TLS.** One file holds the verifier, and a scan keeps the rest of the code from adding another.
- **Misrouted plaintext requests.** A keep-alive proxy connection never reaches one host by default.
- **Lost bytes on a Tunnel decision.** The ClientHello bytes are kept and replayed.
- **Half-built Sessions.** A tap connection exists only for a fully paired connection.

## Related Documents

- [Passive Parser Contract](passive-parser-contract.md) - The same removal-of-capability approach for parsers
- [Crate Map and Denied Crates](crate-map.md) - Where `mitm-intercept`, `mitm-ports`, and `mitm-policy` sit
- [CA and Configuration Conventions](ca-and-configuration.md) - The settings table and the exit statuses the relay settings use
- [Hexagonal Ports and Adapters](../practices/code-quality/hexagonal-ports-and-adapters.md) - Where an inbound trait lives
- [Testing with In-Memory Port Doubles and Failure Injection](../practices/code-quality/testing-with-port-doubles.md) - `MemTransport`, `RecordingTap`, and loopback tests
- [Glossary](glossary.md) - Interceptor, Byte_Exact_Relay, Paired_Upstream_Connection, and Intercepted_TLS_Connection
