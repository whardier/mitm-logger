---
title: MITM Logger Overview
description: "Describes what MITM Logger is, how its specs are split, and the order they are built in"
category: project
tags:
inclusion: always
applicableTo:
version: 1.0.0
---

## Core Principle

MITM Logger (`mitm-logger`) is a local TLS-intercepting proxy that continuously records traffic for selected hosts and writes the captured traffic, as structured extract files, to a spool directory for a separate consumer tool to pick up and remove.

An earlier prototype of this project depended on third-party HTTP/2, HPACK, HTTP/1 and WebSocket libraries. None of them could passively observe a byte-exact relay, so every design needed workarounds around them. The project restarts in Rust with a different dependency strategy. The project writes its own lightweight, passive frame handlers for HTTP/1.0, HTTP/1.1, HTTP/2 (including HPACK and multiplexing), WebSocket, and Server-Sent Events. It keeps third-party dependencies for the parts that existing crates serve well: the async runtime, TLS, certificate generation, compression codecs, command-line parsing, configuration, and logging. The project accepts that the self-built protocol layer is a large maintenance commitment, and it therefore requires strong automated verification and a phased roadmap.

The system works as follows:

- An operator creates a local root certificate authority once, with an explicit command-line setup step. The proxy loads and reuses it and refuses to start without it. It issues leaf certificates quickly, each carrying the same names as the upstream server's own certificate, and serves its root certificate from a special URL and from a command-line export so an operator can import it into a local key chain.
- Clients reach the proxy in two ways that share one connection pipeline: as an HTTP proxy (CONNECT and plaintext proxy requests, for clients configured with `http_proxy` and `https_proxy`), and as a transparent proxy on any number of listen ports such as 80 and 443 (for clients whose DNS is redirected to the proxy), where the target comes from the TLS server name or the Host header. A CONNECT request is answered and the connection is then handed to the same pipeline that serves transparent connections.
- For hosts on an allow list, the proxy terminates TLS from the client and opens exactly one upstream TLS connection for that client connection, offering the client's own server name and ALPN protocol list. The client is then given exactly the protocol the upstream server selected, so both sides always speak the same protocol. The proxy relays the decrypted bytes unchanged in both directions and captures by parsing a copy of them. It never pools connections and never translates between protocols. Every other host is tunneled untouched.
- On intercepted hosts the proxy captures complete HTTP exchanges over HTTP/1.0, HTTP/1.1, and HTTP/2 (with multiplexing), individual WebSocket messages (over HTTP/1.1 and over HTTP/2), individual Server-Sent Events, and per-connection session events. Capture is unbounded: every header block, body, message, and event is recorded intact whatever its size, the relay never waits for capture, and captured bytes move from memory to disk as fast as the disk accepts them. A payload above a configurable size is stored as a raw payload file beside the YAML instead of inside it. Removing unwanted large captures from the spool is the job of an external process, not of the proxy.
- Records are grouped into batches. Each batch becomes one YAML 1.2 file that holds one YAML document per record, optionally zstd-compressed. Every file is staged in a temporary area and moved by an atomic same-filesystem rename into a ready area, grouped by host, record kind, and UTC minute, only once it is complete and flushed. Staged files left behind by an earlier process are discarded at startup and never moved. Each process run also writes its own journal files, named with a sortable start time and the process id, that list each batch file as it lands, so a consumer can tail them and resume from where it stopped. The journal is a hint: a file's presence in the ready area, not a journal line, is what makes it complete.
- A separate consumer reads, ingests, and deletes the extract files without coordinating with the proxy. The proxy keeps no ingest state and never reads, moves, or removes a finalized file. Every record carries a tracking identifier and a sequence number, so the consumer can detect records that were lost to a failed write and is expected to accept such gaps.

The project is written in Rust on the tokio runtime, as a hexagonal (ports and adapters) architecture over separately compilable crates, so that the capture and spool logic stays independent of the network, TLS stack, and filesystem.

## Specs

The requirements are split into seven specs, each in `.kiro/specs/mitm-logger-<name>`. They are built in this order, and each depends only on the specs named:

1. **foundation** (builds on nothing): This spec sets up the MITM Logger project: the Cargo workspace and crate layout, the dependency policy that keeps the protocol layer self-built, the configuration and command-line framework, the root certificate authority with its command-line setup and export, and the steering practice that every later spec follows. It delivers no proxying.
2. **wire-http1** (builds on foundation): This spec defines the passive parser contract that every self-built protocol handler follows, and delivers the first handler built to it: the HTTP/1.0 and HTTP/1.1 parser, as a pure library with no network or filesystem access. The relay spec uses its request-head parsing, and the http-capture spec uses the whole parser.
3. **relay** (builds on foundation and wire-http1): This spec delivers the connection pipeline with no capture attached: the proxy and transparent listeners, target identification, host selection and tunneling, TLS interception with protocol mirroring and upstream verification, leaf certificate issuance, the certificate retrieval endpoint, and the byte-exact relay with the tap that later specs attach capture to. Plaintext HTTP proxying arrives with the http-capture spec.
4. **spool** (builds on foundation): This spec delivers the spool: the directory layout and identifiers, atomic staging and finalization, time buckets and sealing, batching, the YAML batch file format and its schema, compression, payload files for large payloads, the finalize journal, and durability. It defines the Record model and the file schema that the capture specs fill, and it is built and tested with synthetic Records, without any network traffic.
5. **http-capture** (builds on wire-http1, relay, and spool): This spec delivers the first end-to-end capture path: it attaches the HTTP/1.x parser to the relay's tap, adds plaintext HTTP proxying, and produces HTTP exchange records and session records with lossless payload handling, content decoding, and header redaction, written through the spool.
6. **ws-sse** (builds on http-capture): This spec delivers WebSocket and Server-Sent Events capture over HTTP/1.1: the WebSocket frame parser with permessage-deflate, the SSE splitter, and the per-message and per-event records with their ordering and integrity rules. The same parsers and records are reused over HTTP/2 by the http2 spec.
7. **http2** (builds on http-capture and ws-sse): This spec delivers HTTP/2: the HPACK decoder, frame parsing, multiplexed stream tracking, pushed exchanges, cleartext HTTP/2, and the HTTP/2 forms of exchange, WebSocket, SSE, and session capture.

The relay and spool specs do not depend on each other and can be built in parallel.

## Rules

- Each spec carries its own verification requirement: property tests, fuzz targets, conformance tests, and integration tests land with the code they check, not at the end of the project.
- A spec is complete only when the CI commands of Requirement 1 criterion 10 of the foundation spec and every test the spec adds pass.
- A requirement lives in exactly one spec. A cross-reference to another spec names it, as in "Requirement 2 criterion 4 of the spool spec".
- Terms are defined only in `.kiro/steering/project/glossary.md`.
- The gates between specs, the specs that are expected to change, and the rules for syncing a spec are in `.kiro/steering/project/spec-execution.md`, which is loaded whenever a file under `.kiro/specs/` is read or written.
