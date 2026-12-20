# Requirements Document

## Introduction

This spec sets up the MITM Logger project: the Cargo workspace and crate layout, the dependency policy that keeps the protocol layer self-built, the configuration and command-line framework, the root certificate authority with its command-line setup and export, and the steering practice that every later spec follows. It delivers no proxying.

This spec is the first of the project and builds on no other spec.

The system overview and the order of the specs are in `.kiro/steering/project/overview.md`. A cross-reference to another spec names it, as in "Requirement 2 criterion 4 of the spool spec", where the spec named X is `.kiro/specs/mitm-logger-X`.

## Glossary

Every term written with capitals and underscores, such as Passive_Parser or Batch_File, is defined once for all specs of this project in `.kiro/steering/project/glossary.md`. This spec introduces no term outside that glossary.

## Requirements

### Requirement 1: Workspace setup and architecture

**User Story:** As a maintainer, I want a clean Cargo workspace with one crate per concern and a hexagonal structure, so that protocol handlers and domain logic can be developed, tested, and fuzzed independently of the network stack.

#### Acceptance Criteria

1. THE Workspace SHALL contain a binary crate named `mitm-logger` and library crates for each of: HTTP/1.x (`mitm-http1`), HTTP/2 with HPACK (`mitm-http2`), WebSocket (`mitm-ws`), Server-Sent Events (`mitm-sse`), the Record types (`mitm-record`), the Capture_Engine (`mitm-capture`), the Spool_Writer (`mitm-spool`), the Redactor and Host_Filter (`mitm-policy`), the CA_Provider (`mitm-ca`), and the Interceptor (`mitm-intercept`).
2. THE Workspace SHALL declare one Rust edition, one minimum supported Rust version, and one shared dependency version table in the root `Cargo.toml`, and every member crate SHALL inherit them.
3. THE Wire_Crates SHALL declare `#![forbid(unsafe_code)]` and SHALL depend on no crate that performs network or filesystem access.
4. THE MITM_Logger SHALL have all first-party source code compiled into its executable written in Rust, running on the tokio runtime.
5. THE Domain_Core SHALL define the proxy transport, the filesystem, and the clock as Ports, and SHALL route every network access, file or directory operation, current-time read, and timed wait through those Ports instead of calling the standard library or tokio facilities directly.
6. THE Domain_Core crates SHALL have no direct or transitive dependency on any Adapter crate or on the binary crate, and the binary crate SHALL be the only crate that constructs Adapters and connects them to Ports.
7. THE Domain_Core crates SHALL be constructible and testable with in-memory test doubles for the three Ports, such that Domain_Core tests open no network socket, create no file on disk, and read no system clock.
8. THE MITM_Logger SHALL build as exactly one executable per supported target, where the supported targets are Linux (x86_64 and aarch64) and macOS (x86_64 and aarch64).
9. WHEN the executable starts on a supported target with a configured CA path, Spool path, and listen address, THE MITM_Logger SHALL start and accept proxy connections with no language interpreter, virtual machine, or separately installed runtime, loading no shared library other than the operating system's C runtime and system libraries.
10. WHEN `cargo build --workspace`, `cargo test --workspace`, `cargo fmt --check`, and `cargo clippy --workspace --all-targets -- -D warnings` run on a clean checkout, THE Workspace SHALL complete each command with exit status zero.
11. THE Workspace SHALL keep build output in `target/` and scratch material in `tmp/`, and both directories SHALL be excluded from version control.
12. THE Workspace SHALL declare `publish = false` once in the root `Cargo.toml` shared package table, and every member crate, including the binary crate, SHALL inherit it, so that no Workspace crate can be published to crates.io.
13. THE Workspace SHALL NOT require any member crate name to be unique on crates.io, and SHALL reference every internal crate by path dependency.
14. THE Workspace SHALL give no member crate a name that equals the name of a crate in its resolved third-party dependency graph, or the name of a Rust standard library crate (`core`, `alloc`, `std`, `test`, `proc_macro`).
15. THE Workspace SHALL distribute MITM_Logger only as per-target executables attached to GitHub releases, and SHALL NOT distribute it through a crate registry.
16. THE Workspace SHALL define every Record type in the Domain_Core crate `mitm-record`, which depends on no other first-party crate except the Ports crate where it needs one, so that `mitm-spool` and `mitm-capture` both use the Record types without depending on each other.
17. THE Domain_Core SHALL define the clock Port with a wall-clock reading, a monotonic reading that wall-clock changes do not affect, and a timed wait, so that elapsed-time limits such as the Batch_Age_Limit never depend on the wall clock.

### Requirement 2: Dependency policy

**User Story:** As a maintainer, I want the protocol layer to stay self-built, so that we control byte-level behavior and avoid re-encoding by third-party libraries.

#### Acceptance Criteria

1. THE Workspace SHALL contain no Denied_Crate anywhere in its resolved dependency graph, including transitive dependencies.
2. Withdrawn: mechanical enforcement through `cargo-deny` added more moving parts than it was worth. Criterion 1 is upheld by the dependency steering and by human review.
3. THE Workspace SHALL permit direct dependencies only for these purposes: the async runtime (`tokio`, `tokio-util`), byte buffers (`bytes`), TLS (`rustls`, `tokio-rustls`, `rustls-platform-verifier`), certificate generation and parsing (`rcgen` and its X.509 helpers), compression codecs (`flate2`, `brotli`, `zstd`), command-line parsing, configuration parsing, structured logging, file-system primitives for no-replace rename and durable flush, and test tooling.
4. Withdrawn: the per-crate allow list file is dropped. Criterion 3 is upheld by the dependency steering and by human review.
5. THE Spool_Writer SHALL write YAML with a first-party emitter and SHALL NOT depend on a YAML library outside test code.
6. IF a required capability is available only from a Denied_Crate, THEN THE maintainers SHALL implement the capability inside a Workspace crate rather than add the Denied_Crate.
7. Withdrawn: it applied the `cargo-deny` ban list of criterion 2, which is withdrawn. Criterion 1 still covers normal, build, and development dependencies, and the dependency steering says so.

### Requirement 3: Certificate authority persistence

**User Story:** As an operator, I want a stable local root CA that survives restarts, so that I trust one certificate once.

#### Acceptance Criteria

1. WHEN the user runs `mitm-logger ca init` and neither the CA key file nor the CA certificate file exists at the configured CA path, THE CA_Provider SHALL generate a CA with a new key pair and a self-signed certificate marked as a CA permitted to sign certificates, valid for 10 years from the generation time, persist it as in criterion 2, print the CA_Fingerprint, and exit with status zero.
2. WHEN the CA_Provider generates a CA, THE CA_Provider SHALL create the directory with owner-only access if it does not exist, write the key and the certificate to temporary files in that directory with the key readable and writable by the owner only, flush both to stable storage, and only then move them to their final names without replacing an existing file, the key file first and the certificate file last.
3. WHEN MITM_Logger starts and both files exist, THE CA_Provider SHALL load the existing CA before MITM_Logger accepts any proxy connection, without generating a replacement and without modifying either file, so that the CA_Fingerprint after startup equals the fingerprint of the certificate file before startup.
4. IF, when MITM_Logger starts, neither CA file exists, exactly one of the two files exists, either file cannot be read or parsed, the key does not match the certificate, or the certificate is not valid at the current time, THEN THE MITM_Logger SHALL write an error naming the configured CA path and the cause (and, when neither file exists, the `mitm-logger ca init` command), exit with a non-zero status without accepting any proxy connection, and leave every CA file unmodified without generating a CA.
5. IF the existing CA key file grants any permission to group or other users, THEN THE MITM_Logger SHALL write an error naming the file and its permissions, exit with a non-zero status without accepting any proxy connection, and leave the file and its permissions unchanged.
6. THE Config_File SHALL define the CA path, with a documented default under the user's configuration directory.
7. THE MITM_Logger SHALL generate a CA only when the user runs `mitm-logger ca init`, and never when starting the proxy or running any other command.
8. IF the user runs `mitm-logger ca init` and either CA file already exists at the configured CA path, THEN THE MITM_Logger SHALL write an error naming the existing file, exit with a non-zero status, and leave every existing file unmodified.
9. IF generating or persisting the CA fails during `mitm-logger ca init`, THEN THE MITM_Logger SHALL write an error naming the configured CA path and the cause, delete the temporary files it created, and exit with a non-zero status.

### Requirement 4: Certificate export from the command line

**User Story:** As an operator, I want to export the root certificate and its fingerprint from the command line, so that I can import it into my local key chain and check what I trust.

#### Acceptance Criteria

1. THE MITM_Logger SHALL render the CA_Fingerprint identically in the startup log entry, the root path response, and the `ca fingerprint` command output.
2. WHEN the user runs `mitm-logger ca export` with an optional output file argument, THE MITM_Logger SHALL write the CA certificate in PEM form to that file or to standard output, write no private key material, and exit with status zero.
3. WHEN the user runs `mitm-logger ca export --format der`, THE MITM_Logger SHALL write the CA certificate in DER form.
4. WHEN the user runs `mitm-logger ca fingerprint`, THE MITM_Logger SHALL print the CA_Fingerprint and exit with status zero.
5. IF the user runs `mitm-logger ca export` or `mitm-logger ca fingerprint` and no usable CA exists at the configured CA path, THEN THE MITM_Logger SHALL write the error of Requirement 3 criterion 4, produce no certificate or fingerprint output, generate no CA, and exit with a non-zero status.

### Requirement 5: Configuration, command line, and signals

**User Story:** As an operator, I want the proxy configured from a file and command-line flags with clear failures at startup, so that a bad setting never produces a half-working proxy.

#### Acceptance Criteria

1. THE MITM_Logger SHALL read settings from a Config_File and from command-line flags, with a flag overriding the same setting in the Config_File, and SHALL document the default for every setting.
2. THE Config_File SHALL support the CA path and every setting that any spec of this project defines, and each spec SHALL add its settings to the Config_File and to the command line under criteria 1 and 3.
3. IF any setting is invalid, THEN THE MITM_Logger SHALL write an error naming the setting and the value, exit with a non-zero status, and accept no connection.
4. WHEN MITM_Logger receives SIGINT or SIGTERM, THE MITM_Logger SHALL begin a Graceful_Shutdown: stop accepting connections, end captured Sessions with end reason shutdown, finalize all Batches as in Requirement 4 criterion 5 of the spool spec, and exit with status zero.
5. THE MITM_Logger SHALL write structured log entries with a level, a timestamp, and named fields, and SHALL NOT write the value of any header in the Redacted_Header_Names, any CA private key material, or any captured payload to the log.
6. WHEN the user runs `mitm-logger --help` or `mitm-logger <subcommand> --help`, THE MITM_Logger SHALL print usage for every flag and subcommand and exit with status zero.
7. WHEN MITM_Logger receives a second SIGINT or SIGTERM while a Graceful_Shutdown is in progress, THE MITM_Logger SHALL stop the shutdown and exit immediately with a non-zero status.

### Requirement 6: Development and testing steering

**User Story:** As a maintainer, I want every spec of this project to leave behind good development and testing steering, so that later specs start from proven conventions instead of rediscovering them.

#### Acceptance Criteria

1. WHEN the design.md of any spec of this project is complete, THE project SHALL add or update Development_Steering that records the conventions that design commits to, including, for this spec, the Port and Adapter boundary of Requirement 1, the dependency policy of Requirement 2, and the crate naming and publishing policy of Requirement 1 criteria 12 to 15, and, for the parser contract, Requirement 1 of the wire-http1 spec.
2. WHEN the design.md of any spec of this project is complete, THE project SHALL add or update Testing_Steering that records the verification approach that design commits to, including its property-based, fuzz, conformance, integration, crash, and in-memory Port double testing.
3. THE tasks.md of every spec of this project SHALL include at least one task that reviews and updates the Development_Steering and the Testing_Steering.
4. WHEN a task of any spec of this project introduces a convention, pattern, or test technique that no Steering_Document covers, THE project SHALL record it in the matching Steering_Document before that task is marked complete.
5. WHEN a task of any spec of this project shows that a Steering_Document is wrong, incomplete, or contradicts another Steering_Document, THE project SHALL correct the Steering_Document before that task is marked complete.
6. THE project SHALL keep guidance that applies to any Rust workspace in Steering_Documents separate from guidance that applies only to MITM_Logger, so that new specs can reuse the general guidance.
7. THE project SHALL place each new Steering_Document under the Steering_Directory in the existing category directories, and SHALL NOT duplicate or contradict an existing Steering_Document.
8. WHEN a spec of this project is complete, THE project SHALL have reviewed the Development_Steering and the Testing_Steering for it, and SHALL have a passing CI run of every command in Requirement 1 criterion 10 and of every test that spec adds.
9. THE project SHALL write each Steering_Document in the form of the existing Steering_Documents: a core principle, enforceable rules, and before-and-after examples taken from this repository's code once it exists.
10. THE project SHALL keep a `README.md` at the repository root that describes what MITM_Logger does and how to build, configure, and run it as built so far, and SHALL record in a Steering_Document that every task of every spec that changes user-visible behavior, commands, flags, settings, files, build or test steps, or the status of a spec updates `README.md` before that task is marked complete.
11. WHEN this spec is complete, THE `README.md` SHALL describe the project purpose and scope, the status of each spec, the supported targets, how to build and test, the `mitm-logger` commands and flags, the configuration file and its settings, the CA layout and trust steps, the exit statuses, the Workspace layout, and the dependency and development rules, and MAY carry status badges.
12. THE project SHALL record in a Steering_Document the trunk-based development workflow: short-lived branches taken from `main`, changes reach `main` only through a reviewed pull request that passes CI, pull request titles in the conventional commit form, squash merge, and `README.md` and steering updates checked in the pull request. Superseded in part by criterion 13.
13. THE project SHALL send all spec work (the requirements, design, and tasks of a spec, and the code, tests, and documentation that a spec's tasks produce) to `main` only through a pull request, and MAY allow other small changes to be pushed to `main` directly when the maintainer chooses, with repository branch protection optional and an agent never merging or enabling auto-merge on its own initiative.
14. THE project SHALL keep a `docs/` directory at the repository root with one Markdown document per major concept, at least the architecture overview, interception, spooling, configuration, the certificate authority, and wire parsing, each stating what is built, what is designed and not built, and what is planned, with links to the spec that delivers each part, and every task that changes behavior that a document describes SHALL update that document before the task is marked complete.

### Requirement 7: Verification

**User Story:** As a maintainer, I want the foundation checked automatically, so that every later spec starts from a workspace that builds, tests, and enforces its policies.

#### Acceptance Criteria

1. THE Workspace SHALL include tests that run `mitm-logger ca init`, `mitm-logger ca export`, and `mitm-logger ca fingerprint` against a temporary CA path and check the files created, their permissions, the output, and each failure of Requirement 3 criteria 4, 8, and 9.
2. THE Workspace SHALL include tests that a command-line flag overrides the same Config_File setting and that an invalid setting fails as Requirement 5 criterion 3 specifies.
3. WHEN this spec is complete, THE Workspace SHALL have a passing CI run of every command in Requirement 1 criterion 10 and of every test this spec adds.

### Requirement 8: Non-goals

**User Story:** As a maintainer, I want the project's exclusions stated once, so that no spec or task grows into features the project has decided not to build.

#### Acceptance Criteria

1. THE MITM_Logger SHALL NOT implement HTTP/3 or QUIC as part of the foundation specification.
2. THE MITM_Logger SHALL NOT implement a SOCKS listener.
3. THE MITM_Logger SHALL NOT connect to an upstream server through another proxy.
4. THE MITM_Logger SHALL NOT present a client certificate to an upstream server or request one from a client.
5. THE MITM_Logger SHALL NOT imitate the TLS fingerprint of the client toward the upstream server.
