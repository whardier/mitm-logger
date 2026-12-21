# MITM Logger

[![CI](https://github.com/whardier/mitm-logger/actions/workflows/ci.yml/badge.svg)](https://github.com/whardier/mitm-logger/actions/workflows/ci.yml)
[![Release](https://github.com/whardier/mitm-logger/actions/workflows/release.yml/badge.svg)](https://github.com/whardier/mitm-logger/actions/workflows/release.yml)

MITM Logger (`mitm-logger`) is a local TLS-intercepting proxy that is meant to record traffic for selected hosts and write it, as structured extract files, to a spool directory for a separate consumer tool.

**Status: early development. No proxying exists yet.** The sections "Goal" and "Planned" describe the intended system. The section "What is built today" describes what the code does now.

## Goal

This section describes the intended system, not the current code.

- An operator creates a local root certificate authority once, with an explicit command. The proxy loads and reuses it and refuses to start without it. It issues leaf certificates that carry the same names as each upstream server's certificate.
- Clients reach the proxy as an HTTP proxy (CONNECT and plaintext proxy requests) or as a transparent proxy on any number of listen ports, such as 80 and 443.
- For hosts on an allow list, the proxy terminates TLS from the client, opens exactly one upstream TLS connection per client connection, and gives the client the protocol the upstream server selected. It relays the decrypted bytes unchanged and captures by parsing a copy. Every other host is tunneled untouched.
- It captures HTTP/1.0, HTTP/1.1, and HTTP/2 exchanges, WebSocket messages, Server-Sent Events, and per-connection session events.
- Records are grouped into YAML 1.2 batch files (optionally zstd-compressed), staged in a temporary area and moved by atomic rename into a ready area grouped by host, record kind, and UTC minute. A separate consumer reads and deletes them.
- The HTTP/1, HTTP/2 with HPACK, WebSocket, and Server-Sent Events handlers are written in this repository as passive parsers. Third-party HTTP, HTTP/2, HPACK, WebSocket, and MITM proxy libraries are not used.

The full description is in [overview.md](.kiro/steering/project/overview.md).

## Documentation

The [docs](docs/README.md) directory explains each major concept and says which parts are built, which are designed and not built, and which are planned:

- [Architecture overview](docs/architecture.md)
- [Interception](docs/interception.md): designed, not built
- [Spooling](docs/spooling.md), [record format](docs/record-format.md), [configuration](docs/configuration.md), [certificate authority](docs/certificate-authority.md), and [wire parsing](docs/wire-parsing.md): built (the spooling and record format documents are brought to that state by task 15.7 of the spool spec)
- [Development](docs/development.md)

## Spec status

The work is split into seven specs under `.kiro/specs/mitm-logger-<name>`, built in this order. This table equals the Current State section of [spec-execution.md](.kiro/steering/project/spec-execution.md).

| Spec | requirements.md | design.md | tasks.md |
|---|---|---|---|
| foundation | drafted | complete | complete (spec complete) |
| wire-http1 | drafted | complete | complete (spec complete) |
| relay | drafted | complete | not started |
| spool | drafted | complete | drafted, no task started |
| http-capture | drafted | not started | not started |
| ws-sse | drafted | not started | not started |
| http2 | drafted | not started | not started |

## What is built today

The foundation spec is complete. It delivers the Workspace, the command line, configuration, the root CA, logging, and signal handling. The spool spec has built the Spool writer (`mitm-spool`), which nothing feeds yet.

Built:

- `mitm-logger ca init`, `ca export`, and `ca fingerprint`.
- `mitm-logger run`, which loads the CA, logs its fingerprint, starts the Spool writer when a Spool path is set, and waits for SIGINT or SIGTERM. SIGHUP rotates the journal. It then exits with status 0.
- The Spool writer (`mitm-spool`): the layout, batching, YAML 1.2 Batch_Files with optional zstd compression, Payload_Files, atomic landing, the journal, and startup recovery, described under "The Spool" below. It is tested with synthetic Records. With `--spool-path`, `run` starts it and finalizes it at shutdown. No Records are fed into it yet, because capture is not built.
- Configuration from flags, a Config_File, and defaults.
- Log output to standard error, as text or JSON.

Planned, not built:

- Listeners, host selection, TLS interception, and the relay: relay spec.
- Attaching the HTTP/1.x parser to relayed bytes: relay spec (request-head parsing) and http-capture spec (whole parser).
- HTTP capture and plaintext proxying: http-capture spec.
- WebSocket and Server-Sent Events capture: ws-sse spec.
- HTTP/2: http2 spec.

`run` therefore opens no sockets and captures nothing.

The wire-http1 spec has built `mitm-http1`, a library. It is a passive HTTP/1.0 and HTTP/1.1 parser: `Parser::push` and `Parser::end` take the bytes of one direction of a connection and append typed events (message heads, body data, anomalies, errors) to a list, and the parser never produces bytes for a peer. It has no network or filesystem access, depends only on `bytes`, and no listener, command, or setting uses it. The wire-http1 spec is complete.

## Supported targets

CI builds, tests, and checks the executable on these targets ([ci.yml](.github/workflows/ci.yml)), on every pull request that targets `main` and on every push to `main`, and the release workflow builds one executable per target:

| Operating system | x86_64 | aarch64 |
|---|---|---|
| Linux | yes | yes |
| macOS | yes | yes |

CI also checks that the release executable loads only the operating system's C runtime and system libraries.

## Toolchain

The Workspace uses Rust edition 2024 and declares `rust-version = "1.100"` in [Cargo.toml](Cargo.toml), which is the stable release at the time of writing. CI installs the current stable toolchain with `rustfmt` and `clippy`, so the declared minimum is the toolchain CI uses.

## Build and test

Run these from the repository root:

```sh
cargo build --workspace
cargo build --release --package mitm-logger
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
cargo xtask check
```

`cargo xtask check` is an alias for the `xtask` crate (see [.cargo/config.toml](.cargo/config.toml)). It checks crate layering, the dependency policy, a source scan, and manifest and gitignore rules. CI runs the same commands. The release executable is `target/release/mitm-logger`.

### HTTP/1.x parser tests

`cargo test --workspace` includes the `mitm-http1` tests, which live in [crates/mitm-http1/tests](crates/mitm-http1/tests). To run only them:

```sh
cargo test -p mitm-http1
```

They consist of unit tests, `proptest` property tests (`prop_*.rs`: split and interleaving invariance, never-panics, bounded buffering, round trip, framing, anomalies), conformance vectors (`conformance.rs`, with files under `tests/vectors`), and regression inputs (`regressions.rs`, with files under `tests/regressions`). A failing property test records its input in a `*.proptest-regressions` file beside it, and later runs replay it first.

### Fuzzing the HTTP/1.x parser

The fuzz target is the crate [fuzz](fuzz), which is outside the Workspace and is not built by the commands above. It needs the nightly toolchain and `cargo-fuzz`:

```sh
cargo install cargo-fuzz --locked
cd fuzz
cargo +nightly fuzz run http1 -- -max_total_time=60 -timeout=10
```

It starts from the seed corpus in `fuzz/corpus/http1`, and fails on a panic, an out-of-memory result, or a hang. Crash inputs are written to `fuzz/artifacts/http1/`, which Git ignores. The `Fuzz http1` job of [ci.yml](.github/workflows/ci.yml) runs the same command on Linux (`ubuntu-24.04`) as a separate job outside the four-runner matrix.

## Commands

```text
mitm-logger [OPTIONS] [COMMAND]
```

| Command | Effect |
|---|---|
| `run` | Load the root CA, start the Spool writer when a Spool path is set, and run until SIGINT or SIGTERM. This is the default: a bare `mitm-logger` runs `run`. |
| `ca init` | Create the root CA at the CA path and print its fingerprint. Fails if a CA already exists there. |
| `ca export [--format pem\|der] [OUTPUT_FILE]` | Write the CA certificate, never the private key, to `OUTPUT_FILE` or to standard output. The format defaults to `pem`. An existing output file is overwritten. |
| `ca fingerprint` | Print the SHA-256 fingerprint of the CA certificate. |

Global flags are accepted before or after any subcommand:

| Flag | Setting | Meaning |
|---|---|---|
| `--config <FILE>` | none | Path of the Config_File. |
| `--ca-path <DIR>` | `ca.path` | Directory that holds the CA key and certificate. |
| `--log-level <LEVEL>` | `log.level` | `error`, `warn`, `info`, `debug`, or `trace`. |
| `--log-format <FORMAT>` | `log.format` | `text` or `json`. |
| `--spool-path <DIR>` | `spool.path` | Directory of the Spool. Absolute. Without it there is no Spool. |
| `--batching <BOOL>` | `spool.batching` | `true` or `false`. |
| `--batch-record-limit <COUNT>` | `spool.batch_record_limit` | Records per Batch, 1 to 1000000. |
| `--batch-age-limit <SECONDS>` | `spool.batch_age_limit` | Seconds an open Batch may age, 1 to 3600. |
| `--batch-byte-limit <BYTES>` | `spool.batch_byte_limit` | Serialized Batch size that finalizes it, at least 1. |
| `--inline-payload-limit <BYTES>` | `spool.inline_payload_limit` | Largest payload written inline, at least 0. |
| `--compression <BOOL>` | `spool.compression` | `true` or `false`. |
| `--session-batching <MODE>` | `spool.session_batching` | `per-host` or `per-session`. |
| `--journal-rotation <BOOL>` | `spool.journal_rotation` | `true` or `false`. |

`-h`, `--help`, `-V`, and `--version` are also accepted. Every subcommand has its own `--help`.

Results go to standard output. Errors and log entries go to standard error. Nothing is written to standard output on failure.

## Configuration

Each setting resolves as flag, then Config_File, then default.

| Setting | Config_File key | Flag | Default | Valid values |
|---|---|---|---|---|
| CA path | `ca.path` | `--ca-path` | `<user config dir>/mitm-logger/ca` | An absolute, non-empty path |
| Log level | `log.level` | `--log-level` | `info` | `error`, `warn`, `info`, `debug`, `trace` |
| Log format | `log.format` | `--log-format` | `text` | `text`, `json` |
| Spool path | `spool.path` | `--spool-path` | none: no Spool | An absolute, non-empty path |
| Batching | `spool.batching` | `--batching` | `true` | `true`, `false` |
| Batch_Record_Limit | `spool.batch_record_limit` | `--batch-record-limit` | `1000` | Whole number 1 to 1,000,000 |
| Batch_Age_Limit | `spool.batch_age_limit` | `--batch-age-limit` | `60` (seconds) | Whole number 1 to 3,600 |
| Batch_Byte_Limit | `spool.batch_byte_limit` | `--batch-byte-limit` | `67108864` (64 MiB) | Whole number of at least 1 |
| Inline_Payload_Limit | `spool.inline_payload_limit` | `--inline-payload-limit` | `1048576` (1 MiB) | Whole number of at least 0 |
| Compression | `spool.compression` | `--compression` | `false` | `true`, `false` |
| Session batching | `spool.session_batching` | `--session-batching` | `per-host` | `per-host`, `per-session` |
| Journal rotation | `spool.journal_rotation` | `--journal-rotation` | `true` | `true`, `false` |

The user config dir is `$XDG_CONFIG_HOME/mitm-logger`, or `$HOME/.config/mitm-logger` when `XDG_CONFIG_HOME` is unset or empty.

The Config_File is TOML. It is read from `--config`, or from `<user config dir>/mitm-logger/config.toml`. A missing file at the default path means no file. A missing file named by `--config` is an error. Unknown keys are rejected.

```toml
[ca]
path = "/home/alice/.config/mitm-logger/ca"

[log]
level = "debug"
format = "json"

[spool]
path = "/var/lib/mitm-logger/spool"
batch_age_limit = 30
compression = true
```

The spool settings are read, merged, and validated through `mitm_spool::SpoolConfig::validate`. The booleans take an explicit value (`--batching false`). Every spool value is validated even when no Spool path is set, and even when a flag overrides a Config_File value, so an invalid value exits with status 2 on every command, including `ca fingerprint`.

### `run` with a Spool path

Without `--spool-path` (or `spool.path`), `run` creates no Spool and touches no file for it. With one, `run` starts the Spool writer after the CA load and logs `spool writer started`:

```sh
mitm-logger ca init
mitm-logger --spool-path /var/lib/mitm-logger/spool run
```

- It creates `<spool>/lock`, `<spool>/tmp/`, `<spool>/ready/`, and `<spool>/journal/`, and one Journal_File in `journal/` named `<UTC timestamp>_<pid>.log`, for example `20261221T165807.595431766Z_1065787.log`.
- SIGHUP closes the current Journal_File and creates a new one whose name sorts later. The newer file shows that the SIGHUP was handled. SIGHUP never starts a shutdown, and without a Spool path it does nothing.
- SIGINT or SIGTERM finalizes every open Batch, closes the Journal_File, releases the lock, and exits with status 0. `tmp/` is then empty.
- A Spool that cannot be started (for example the path is a file, or another process holds the lock) logs `spool writer failed to start`, prints the cause to standard error, and exits with status 1 before anything else runs.
- Nothing writes Records yet, so the Journal_File stays empty and `ready/` has no Batch_File until the capture specs are built.
- Checked with `--ca-path` and `--spool-path` under a scratch directory: after SIGHUP the journal directory held two files, and after SIGTERM `run` exited with status 0 and left `tmp/` empty.

Every value is validated before the CA is loaded, including a Config_File value that a flag overrides. An invalid value is reported as `invalid setting <setting> = "<value>": <reason>` and exits with status 2.

## The Spool

The Spool is the directory at the Spool path. A separate Consumer reads and deletes from it. The code is the `mitm-spool` crate, and the file format rules are in [spool-format.md](.kiro/steering/project/spool-format.md). [docs/spooling.md](docs/spooling.md) explains the design.

```text
<spool>/                 mode 0700
  lock                   advisory lock; a second process fails to start
  tmp/                   Staging_Files only; a Consumer ignores it
  ready/                 a Consumer reads only here
    <host-dir>/<kind>/<YYYYMMDD>/<HH>/<MM>/<batch-id>.yaml[.zst]
    <host-dir>/payload/<record-id>_<tag>.bin
  journal/               one or more Journal_Files
```

- `<kind>` is `http`, `ws`, `sse`, or `session`. `<host-dir>` is the Normalized_Host when it is a Plain_DNS_Name, and otherwise `_` followed by the host with each byte outside `[a-z0-9.-]` written as `_` and two lowercase hex digits. The minute is the UTC minute of the Batch_File's Finalize_Time.
- A Batch_File is one YAML 1.2 stream with one document per Record, with the extension `.yaml`, or `.yaml.zst` when `spool.compression` is true. A payload larger than `spool.inline_payload_limit` is stored as a Payload_File (`.bin`) in the host's `payload/` directory instead of inside the YAML.
- Every file is written in `tmp/` and moved into `ready/` by an atomic rename on the same filesystem, so a file in `ready/` is complete. A Batch is finalized when it reaches `spool.batch_record_limit` Records, `spool.batch_age_limit` seconds, or `spool.batch_byte_limit` serialized bytes, and at shutdown.
- A Journal_File is named `<UTC timestamp>_<pid>.log`, mode 0600, and holds one line per Batch_File that the process moved into `ready/`: its path relative to the Spool path, then LF. The journal is a hint: presence in `ready/` is what makes a Batch_File complete. A Journal_File is final once a Journal_File with a later timestamp exists. With `spool.journal_rotation` true, the writer also starts a new Journal_File at 64 MiB or one hour of age. SIGHUP starts a new one at any time, so an external tool such as logrotate can rename or compress the old one.
- After an abrupt kill or a power loss, `ready/` holds only complete files. At the next start, the writer deletes the Ready_Area files named by a leftover Landing_Manifest, then every Staging_File in `tmp/`, and never completes or moves them. Records of a Batch that was still open are lost, and the Consumer sees a gap in the sequence numbers. After a power loss a Batch_File may exist without a Journal_Line, because journal lines are not flushed to stable storage one by one.

The settings are in the table under "Configuration". Building the Spool needs a C compiler, because `zstd` builds and statically links its C library. `libc` is used by `mitm-fs` for the no-replace rename, and `saphyr`, a YAML 1.2 reader, is used only by `mitm-spool` tests.

## Root CA

Create the CA once, then use it. `run`, `ca export`, and `ca fingerprint` never create, repair, or change a CA, and `ca init` never replaces one.

```sh
mitm-logger ca init
mitm-logger ca fingerprint
mitm-logger ca export ca-cert.pem
```

`ca init` and `ca fingerprint` print the fingerprint: the SHA-256 hash of the DER encoding of the certificate, as 64 lowercase hexadecimal characters. The certificate is a self-signed EC certificate with the subject `CN=MITM Logger Local CA`, valid for 10 years.

The CA directory is the CA path:

```text
<ca path>/            mode 0700
  ca-key.pem          mode 0600   private key
  ca-cert.pem         mode 0644   self-signed certificate
```

`mitm-logger` refuses to load a key file that grants any permission to group or other users, and it leaves the mode unchanged. It reports a missing CA, a half-present CA, an unreadable file, a key that does not match the certificate, and an expired certificate, each with the CA path, and it names `mitm-logger ca init` when no CA exists. The private key is never exported, logged, or printed.

### Trusting the root certificate

These steps are generic suggestions and have not been tested by this project. Adjust them to your system. Trust the certificate only on machines you control, and compare the fingerprint first: the output of `openssl x509 -in ca-cert.pem -noout -fingerprint -sha256` is the same hash, written in uppercase with colons. Anyone who holds `ca-key.pem` can impersonate any site to a machine that trusts this certificate.

macOS, system keychain:

```sh
sudo security add-trusted-cert -d -r trustRoot -k /Library/Keychains/System.keychain ca-cert.pem
```

Debian and Ubuntu:

```sh
sudo cp ca-cert.pem /usr/local/share/ca-certificates/mitm-logger-ca.crt
sudo update-ca-certificates
```

Fedora and RHEL:

```sh
sudo cp ca-cert.pem /etc/pki/ca-trust/source/anchors/mitm-logger-ca.pem
sudo update-ca-trust
```

Some applications, such as Firefox and Java, keep their own trust store and need the certificate imported there.

The macOS trust steps are untested: CI builds on macOS but does not run them. Running the proxy in Docker on macOS is a likely route. No Docker image or Dockerfile is provided yet. One is planned, and no spec covers it yet.

## Exit statuses

| Status | Meaning |
|---|---|
| 0 | Success, or graceful shutdown after SIGINT or SIGTERM |
| 1 | CA error, output error, or any other runtime error |
| 2 | Invalid setting, unreadable or invalid Config_File, or a command-line usage error |
| 130 | A second SIGINT or SIGTERM during shutdown; the shutdown is abandoned |

## Workspace layout

Every crate has one layer. Wire crates know only bytes, the Domain_Core knows the Ports, Adapters implement Ports, and only the binary connects them. Only `mitm-http1`, `mitm-ports`, `mitm-record`, `mitm-spool`, `mitm-ca`, `mitm-fs`, `mitm-clock`, `mitm-testkit`, `mitm-logger`, and `xtask` have code today. The other crates are empty placeholders until their specs are built.

| Crate | Layer | Role |
|---|---|---|
| `mitm-http1` | Wire crate | HTTP/1.0 and HTTP/1.1 passive parser |
| `mitm-http2` | Wire crate | HTTP/2 frames and HPACK passive parser |
| `mitm-ws` | Wire crate | WebSocket frame passive parser |
| `mitm-sse` | Wire crate | Server-Sent Events splitter |
| `mitm-ports` | Domain core | The Port traits: clock, filesystem, transport, and the shared host types |
| `mitm-record` | Domain core | Every Record type |
| `mitm-capture` | Domain core | Capture engine |
| `mitm-spool` | Domain core | Spool writer |
| `mitm-policy` | Domain core | Host filter and redactor |
| `mitm-ca` | Adapter | Root CA creation, loading, export, fingerprint |
| `mitm-fs` | Adapter | The real filesystem Port |
| `mitm-clock` | Adapter | The system clock Port |
| `mitm-intercept` | Adapter | Interceptor |
| `mitm-testkit` | Test doubles | In-memory Ports |
| `mitm-logger` | Binary | Command line, configuration, logging, signals |
| `xtask` | Tooling | `cargo xtask check` |

The fuzz crate `fuzz` (package `mitm-fuzz`) is outside the Workspace and is not part of this map.

The authoritative map is [crate-map.md](.kiro/steering/project/crate-map.md).

## Dependency and development rules

The rules live in the steering documents. This README does not copy them.

- Denied crates, crate layering, and where Adapters are built: [crate-map.md](.kiro/steering/project/crate-map.md) and [dependency-policy.md](.kiro/steering/practices/code-quality/dependency-policy.md).
- CA files and configuration conventions: [ca-and-configuration.md](.kiro/steering/project/ca-and-configuration.md).
- Ports and Adapters: [hexagonal-ports-and-adapters.md](.kiro/steering/practices/code-quality/hexagonal-ports-and-adapters.md).
- Terms: [glossary.md](.kiro/steering/project/glossary.md).
- Spec order and gates: [spec-execution.md](.kiro/steering/project/spec-execution.md).
- Keeping this README current: [readme-upkeep.md](.kiro/steering/project/readme-upkeep.md).
- Keeping the concept documents in `docs/` current: [docs-upkeep.md](.kiro/steering/project/docs-upkeep.md).

## Contributing

`main` is the trunk. All spec work reaches it through a squash-merged pull request whose CI checks are green. The maintainer may push other small changes directly, and branch protection is optional. An agent merges or enables auto-merge only when asked. Work on a short-lived branch named `<type>/<slug>` (`feat`, `fix`, `docs`, or `chore`) from an up-to-date `main`, rebase it when `main` moves, and write the pull request title in conventional commit form. The pull request template carries the checklist. The rules, including the optional repository settings the maintainer applies by hand, are in [trunk-based-development.md](.kiro/steering/practices/workflows/trunk-based-development.md).

## License

MIT. See [LICENSE](LICENSE).
