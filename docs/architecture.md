# Architecture overview

| Part | State | Delivered by |
|---|---|---|
| Workspace layers, Ports, Adapters, command line, configuration, root CA, logging, signals | Built | [foundation](../.kiro/specs/mitm-logger-foundation/design.md) |
| HTTP/1.0 and HTTP/1.1 Passive_Parser (`mitm-http1`) | Built | [wire-http1](../.kiro/specs/mitm-logger-wire-http1/design.md) |
| Listeners, Host_Filter, TLS interception, byte-exact relay, tap | Designed, not built | [relay](../.kiro/specs/mitm-logger-relay/design.md) |
| Spool_Writer, Record model, YAML Batch_Files (`mitm-spool`, `mitm-record`), started by `run` when a Spool path is set | Built | [spool](../.kiro/specs/mitm-logger-spool/design.md) |
| Capture_Engine, plaintext proxying, HTTP records | Planned | http-capture (requirements only) |
| WebSocket and Server-Sent Events capture | Planned | ws-sse (requirements only) |
| HTTP/2 and HPACK | Planned | http2 (requirements only) |

**No proxying exists yet.** `mitm-logger run` loads the root CA, logs its fingerprint, and, when a Spool path is set, starts the Spool_Writer. It then waits for SIGINT or SIGTERM. It opens no sockets and captures nothing, so the Spool writer receives no Records. The state of each spec is in [spec-execution.md](../.kiro/steering/project/spec-execution.md).

## What the system is for

MITM_Logger is a local TLS-intercepting proxy. For hosts on an allow list it terminates TLS, relays the decrypted bytes unchanged, and records a copy as structured files in a Spool that a separate Consumer reads and deletes. Every other host is tunneled untouched. The full statement is in [overview.md](../.kiro/steering/project/overview.md).

Two choices shape everything else:

- **The relay never depends on capture.** The Interceptor moves bytes between a client and one Paired_Upstream_Connection, and hands a copy to a tap through a synchronous call that cannot fail. A slow or broken Capture_Engine changes what is recorded and never what a peer receives. See [interception.md](interception.md).
- **The protocol layer is self-built and passive.** The HTTP/1, HTTP/2, HPACK, WebSocket, and Server-Sent Events handlers are written in this repository as Passive_Parsers, because no third-party library can observe a relay without taking part in it. See [wire-parsing.md](wire-parsing.md).

## Layers

The Workspace follows the hexagonal (ports and adapters) pattern. Each crate has exactly one layer, and the layer decides what the crate may depend on.

```mermaid
flowchart TD
    BIN[mitm-logger<br/>binary: composition root]
    subgraph Adapters
        INT[mitm-intercept]
        CA[mitm-ca]
        FS[mitm-fs]
        CLK[mitm-clock]
    end
    subgraph Domain_Core
        POL[mitm-policy]
        CAP[mitm-capture]
        SPL[mitm-spool]
        REC[mitm-record]
        PORTS[mitm-ports<br/>Clock, FileSystem, ProxyTransport]
    end
    subgraph Wire_Crates
        H1[mitm-http1]
        H2[mitm-http2]
        WS[mitm-ws]
        SSE[mitm-sse]
    end
    BIN --> INT
    BIN --> CA
    BIN --> FS
    BIN --> CLK
    INT --> PORTS
    CA --> PORTS
    FS --> PORTS
    CLK --> PORTS
    CAP --> H1
    CAP --> REC
    SPL --> REC
    SPL --> PORTS
    REC --> PORTS
    POL --> PORTS
```

The edges from the Interceptor to `mitm-policy`, `mitm-ca`, and `mitm-http1`, and from the Capture_Engine to the Wire_Crates, belong to designed work and are not in the code yet. The edges from `mitm-spool` to `mitm-record` and `mitm-ports` are built, and the binary connects `mitm-spool` to the real filesystem and clock Adapters. The layer rules:

- A Wire_Crate knows only bytes. It depends on `bytes` and nothing else.
- The Domain_Core knows the Ports: `Clock`, `FileSystem` (with `WritableFile`), and `ProxyTransport` (with `TransportListener`), declared in `mitm-ports`.
- An Adapter implements a Port, or performs network, file, certificate, or clock work.
- Only the `mitm-logger` binary constructs Adapters and connects them. Its `src/lib.rs` is empty and exists only for the self dev-dependency that enables the `test-support` feature.
- A Denied_Crate, any library that provides HTTP, HTTP/2, HPACK, WebSocket, or MITM proxy functionality, never enters the dependency graph.

Today these crates have code: `mitm-http1`, `mitm-ports`, `mitm-record`, `mitm-spool`, `mitm-ca`, `mitm-fs`, `mitm-clock`, `mitm-testkit`, `mitm-logger`, and `xtask`. The others are empty placeholders until their specs are built. The authoritative map, with the dependency rules, is [crate-map.md](../.kiro/steering/project/crate-map.md). The reasons for the layering are in [hexagonal-ports-and-adapters.md](../.kiro/steering/practices/code-quality/hexagonal-ports-and-adapters.md).

## How a connection flows

This is the designed flow. Only the parser stage, the CA that the Interceptor will use, and the Spool_Writer exist as code, and nothing connects them yet.

```mermaid
flowchart LR
    C[client] --> L[listener<br/>Proxy_Listener or<br/>Transparent_Listener]
    L --> R{Host_Filter}
    R -->|not on the allow list| T[Tunnel<br/>bytes only]
    R -->|on the allow list| I[Interceptor<br/>TLS to client and upstream]
    I <--> U[Paired_Upstream_Connection]
    I -->|copy of each relayed chunk| TAP[tap]
    TAP --> CE[Capture_Engine<br/>Passive_Parsers]
    CE -->|Records| SW[Spool_Writer]
    SW -->|Batch_Files, atomic rename| SP[(Spool<br/>ready area)]
    SP --> CO[Consumer]
```

| Stage | What happens | State | Document |
|---|---|---|---|
| Listen and identify | A Proxy_Listener or Transparent_Listener accepts a connection, and the Interceptor finds the Target | Designed, not built (relay) | [interception.md](interception.md) |
| Decide | The Host_Filter decides Tunnel or Intercept from the Target host alone | Designed, not built (relay) | [interception.md](interception.md) |
| Intercept and relay | Leaf_Certificate from the CA, one upstream connection, ALPN mirrored, bytes relayed unchanged | Designed, not built (relay); the CA exists | [interception.md](interception.md), [certificate-authority.md](certificate-authority.md) |
| Tap | A copy of each chunk, written to the peer first, goes to the Capture_Engine | Designed, not built (relay); the relay ships a tap that discards | [interception.md](interception.md) |
| Parse and assemble | Passive_Parsers turn the copy into events, and the Capture_Engine assembles Records | HTTP/1.x parser Built; the Capture_Engine is Planned (http-capture) | [wire-parsing.md](wire-parsing.md) |
| Spool | Records are batched into YAML files and landed by atomic rename | Built (spool); no Record source exists yet | [spooling.md](spooling.md), [record-format.md](record-format.md) |
| Consume | A separate Consumer reads and deletes files | Outside this project | [spooling.md](spooling.md) |

The relay and spool specs do not depend on each other. Each is built and tested without the other: the relay with a tap that discards, the spool with synthetic Records. The http-capture spec is the first to connect them.

## Process lifecycle

Built today, in [configuration.md](configuration.md): the binary validates every setting, installs logging, loads the CA, starts the Spool_Writer when a Spool path is set, and then waits. The first SIGINT or SIGTERM starts a Graceful_Shutdown, which runs registered shutdown hooks in order and exits with status 0. A second signal during shutdown abandons it and exits with status 130. With a Spool path, the `spool` hook finalizes the Spool: it lands every open Batch, closes the Journal_File, and releases the lock. Without one no hook is registered. The relay spec will register its own. SIGHUP never shuts down: it rotates the Journal_File.
