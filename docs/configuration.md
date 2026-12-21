# Configuration

| Part | State | Delivered by |
|---|---|---|
| Config_File, flags, defaults, validation, exit statuses, logging, signals | Built | [foundation](../.kiro/specs/mitm-logger-foundation/design.md) |
| Relay settings (listeners, allow list, upstream CA, and more) | Designed, not built | [relay](../.kiro/specs/mitm-logger-relay/design.md), section "Relay settings" |
| Spool settings and SIGHUP | Designed, not built | [spool](../.kiro/specs/mitm-logger-spool/design.md), section "Settings" |
| Capture settings (redaction, content decoding) | Planned | http-capture (requirements only) |

Everything under "Built" below was read from `crates/mitm-logger/src` and run against the debug binary. The rules that new settings follow are in [ca-and-configuration.md](../.kiro/steering/project/ca-and-configuration.md). The README has the short form.

## Precedence

Each setting resolves in this order, through one function (`config::resolve`):

1. the command-line flag, when given
2. the Config_File value, when present
3. the default

A setting may therefore be given anywhere, and a flag always wins. The global flags `--config`, `--ca-path`, `--log-level`, and `--log-format` are accepted before or after any subcommand. A bare `mitm-logger` runs `run`.

## Built settings

| Setting | Config_File key | Flag | Default | Valid values |
|---|---|---|---|---|
| CA path | `ca.path` | `--ca-path <DIR>` | `<user config dir>/mitm-logger/ca` | An absolute, non-empty path |
| Log level | `log.level` | `--log-level <LEVEL>` | `info` | `error`, `warn`, `info`, `debug`, `trace` |
| Log format | `log.format` | `--log-format <FORMAT>` | `text` | `text`, `json` |

`--config <FILE>` names the Config_File and has no setting of its own.

The user config dir is `$XDG_CONFIG_HOME/mitm-logger`, or `$HOME/.config/mitm-logger` when `XDG_CONFIG_HOME` is unset or empty. The default Config_File is `config.toml` in it.

## The Config_File

The Config_File is TOML with one table per area:

```toml
[ca]
path = "/home/alice/.config/mitm-logger/ca"

[log]
level = "debug"
format = "json"
```

- A missing file at the default path means no file. A missing file named by `--config` is an error.
- Unknown keys are rejected, at the table level and at the key level. A file with `bogus = 1` under `[log]` fails with a TOML error that names the line and says ``unknown field `bogus`, expected `level` or `format` ``.
- Every key is optional.

## Validation

Every value is validated before the CA is loaded, and before any listener will start once listeners exist. This includes a Config_File value that a flag overrides, so a typo in the file is never hidden by a flag:

```text
$ mitm-logger --config inv.toml --log-level debug ca fingerprint     # inv.toml has level = "loud"
mitm-logger: invalid setting log.level = "loud": expected one of error, warn, info, debug, trace
$ echo $?
2
```

An invalid value is reported as `invalid setting <setting> = "<value>": <reason>` and exits with status 2. A flag value that the command-line parser itself rejects, such as `--log-level bogus` or `ca export --format xyz`, is a usage error from the parser (it names the allowed values) and also exits with status 2. `ca.path` must be absolute: `--ca-path relative/dir` fails with `must be an absolute path`, and an empty path fails with `must not be empty`.

## Exit statuses

| Status | Meaning |
|---|---|
| 0 | Success, or Graceful_Shutdown after SIGINT or SIGTERM |
| 1 | CA error, output error, or any other runtime error |
| 2 | Invalid setting, unreadable or invalid Config_File, or a command-line usage error |
| 130 | A second SIGINT or SIGTERM during shutdown; the shutdown is abandoned |

Errors go to standard error and results to standard output. Nothing is written to standard output on failure. Examples of status 1: `ca init` when a CA exists (`refusing to replace it`), `ca fingerprint` with no CA, a key file with group or other permissions, and an output file that cannot be written. Examples of status 2: a missing file named by `--config`, an unknown Config_File key, and an invalid value.

## Logging

Entries go to standard error. Each carries a UTC timestamp, a level, and named fields. Only entries at or above `log.level` are written.

Text format:

```text
2026-12-20T19:14:05.608983Z  INFO mitm_logger::commands: ca loaded ca_fingerprint=8114...786a ca_path=/home/alice/.config/mitm-logger/ca
```

JSON format, one object per line, with the fields under `fields`:

```json
{"timestamp":"2026-12-20T19:10:25.211960Z","level":"INFO","fields":{"message":"shutdown started","signal":"Terminate"},"target":"mitm_logger::shutdown"}
```

Today the process writes two entries at `info` level: `ca loaded` with the `ca_fingerprint` and `ca_path` fields when `run` has loaded the CA, and `shutdown started` with the `signal` field (`Interrupt` or `Terminate`). A second signal during shutdown writes one `warn` entry. With `log.level = "warn"` a normal `run` writes nothing.

A CA private key, a header in the Redacted_Header_Names, and a captured payload are never logged. Code that handles such a value wraps it in a `Secret`, whose `Debug` and `Display` output never reveals the content.

## Signals and shutdown

`run` installs handlers for SIGINT and SIGTERM. The first one starts a Graceful_Shutdown: the registered hooks run in registration order and the process exits with status 0. A second signal while the hooks run drops them, writes a `warn` entry, and exits with status 130. No hook is registered today, so a shutdown completes at once. SIGHUP is not handled yet. The spool design adds it, for journal rotation only: it closes the current Journal_File and starts a new one, and the newer file shows that the signal was handled (see [spooling.md](spooling.md)).

## Planned settings

None of the settings below exists in the code. A flag or a Config_File key named here is rejected today (an unknown flag by the command-line parser, an unknown key by the Config_File reader). The values and defaults are the designs' and may change before they are built. Each has its own page: [interception.md](interception.md) for `relay.*` and [spooling.md](spooling.md) for `spool.*`.

| Area | Settings | Spec |
|---|---|---|
| Relay | `relay.proxy_listen`, `relay.transparent_listen`, `relay.allow_hosts`, `relay.detect_wait_secs`, `relay.upstream_ca_file`, `relay.upstream_addresses`, `relay.cert_path`, `relay.leaf_cache_entries` | relay |
| Spool | `spool.path`, `spool.batching`, `spool.batch_record_limit`, `spool.batch_age_limit`, `spool.batch_byte_limit`, `spool.inline_payload_limit`, `spool.compression`, `spool.session_batching`, `spool.journal_rotation` | spool |
| Capture | The Redacted_Header_Names list and Content_Decoding switch | http-capture |

The relay design validates its settings in `run` only, so a typo in a relay setting never blocks `ca fingerprint`. A violation exits with status 2 before any CA load or listener starts. A listener that cannot be bound, or an upstream CA file that cannot be read, exits with status 1.
