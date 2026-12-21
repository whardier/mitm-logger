# Configuration

| Part | State | Delivered by |
|---|---|---|
| Config_File, flags, defaults, validation, exit statuses, logging, signals | Built | [foundation](../.kiro/specs/mitm-logger-foundation/design.md) |
| Relay settings (listeners, allow list, upstream CA, and more) | Designed, not built | [relay](../.kiro/specs/mitm-logger-relay/design.md), section "Relay settings" |
| Spool settings: parsing, merging, validation | Built | [spool](../.kiro/specs/mitm-logger-spool/design.md), section "Settings" (task 13.1) |
| Spool settings: starting the writer, SIGHUP | Built | [spool](../.kiro/specs/mitm-logger-spool/design.md), task 13.2 |
| Capture settings (redaction, content decoding) | Planned | http-capture (requirements only) |

Everything under "Built" below was read from `crates/mitm-logger/src` and run against the debug binary. The rules that new settings follow are in [ca-and-configuration.md](../.kiro/steering/project/ca-and-configuration.md). The README has the short form.

## Precedence

Each setting resolves in this order, through one function (`config::resolve`):

1. the command-line flag, when given
2. the Config_File value, when present
3. the default

A setting may therefore be given anywhere, and a flag always wins. The global flags `--config`, `--ca-path`, `--log-level`, `--log-format`, and the nine spool flags are accepted before or after any subcommand. A bare `mitm-logger` runs `run`.

## Built settings

| Setting | Config_File key | Flag | Default | Valid values |
|---|---|---|---|---|
| CA path | `ca.path` | `--ca-path <DIR>` | `<user config dir>/mitm-logger/ca` | An absolute, non-empty path |
| Log level | `log.level` | `--log-level <LEVEL>` | `info` | `error`, `warn`, `info`, `debug`, `trace` |
| Log format | `log.format` | `--log-format <FORMAT>` | `text` | `text`, `json` |
| Spool path | `spool.path` | `--spool-path <DIR>` | none: no Spool | An absolute, non-empty path |
| Batching | `spool.batching` | `--batching <BOOL>` | `true` | `true`, `false` |
| Batch_Record_Limit | `spool.batch_record_limit` | `--batch-record-limit <COUNT>` | `1000` | Whole number 1 to 1,000,000 |
| Batch_Age_Limit | `spool.batch_age_limit` | `--batch-age-limit <SECONDS>` | `60` (seconds) | Whole number 1 to 3,600 |
| Batch_Byte_Limit | `spool.batch_byte_limit` | `--batch-byte-limit <BYTES>` | `67108864` (64 MiB) | Whole number of at least 1 |
| Inline_Payload_Limit | `spool.inline_payload_limit` | `--inline-payload-limit <BYTES>` | `1048576` (1 MiB) | Whole number of at least 0 |
| Compression | `spool.compression` | `--compression <BOOL>` | `false` | `true`, `false` |
| Session batching | `spool.session_batching` | `--session-batching <MODE>` | `per-host` | `per-host`, `per-session` |
| Journal rotation | `spool.journal_rotation` | `--journal-rotation <BOOL>` | `true` | `true`, `false` |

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

[spool]
path = "/var/lib/mitm-logger/spool"
batch_age_limit = 30
compression = true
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

The spool values are checked by `SpoolConfig::validate` in `mitm-spool`, whether or not a Spool path is set and whether or not batching is enabled:

```text
$ mitm-logger --batch-age-limit 3601 ca fingerprint
mitm-logger: invalid setting spool.batch_age_limit = "3601": must be a whole number from 1 to 3600
$ mitm-logger --spool-path rel ca fingerprint
mitm-logger: invalid setting spool.path = "rel": must be an absolute, non-empty path
$ mitm-logger --session-batching x ca fingerprint
mitm-logger: invalid setting spool.session_batching = "x": must be per-host or per-session
```

Each exits with status 2. A boolean flag that is not `true` or `false` (`--compression maybe`) is rejected by the command-line parser, also with status 2. `--batch-record-limit -5` is accepted by the parser, so that validation reports the value. With no Spool path, `Settings` holds no Spool configuration: there is no Spool and nothing is written.

Spool settings are read, merged, and validated through `mitm_spool::SpoolConfig::validate`, and `run` starts the Spool writer from them when a Spool path is set. The booleans take an explicit value (`--batching false`). Every spool value is validated even when no Spool path is set, and even when a flag overrides a Config_File value, so an invalid value exits with status 2 on every command, including `ca fingerprint`. `--inline-payload-limit 0` is valid. A Config_File with `[spool]` keys looks like the example above, and `spool.path` there follows the same rule as the flag.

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

Today the process writes these entries at `info` level: `ca loaded` with the `ca_fingerprint` and `ca_path` fields when `run` has loaded the CA, `spool writer started` (with `spool_path`) and `SIGHUP received, rotating the journal`, both only when a Spool path is set, and `shutdown started` with the `signal` field (`Interrupt` or `Terminate`). A failed Spool start writes `spool writer failed to start` at `error`, with `spool_path` and `error`. Without a Spool path, SIGHUP writes `SIGHUP received, no spool to rotate` at `debug`. A second signal during shutdown writes one `warn` entry. With `log.level = "warn"` a normal `run` writes nothing.

A CA private key, a header in the Redacted_Header_Names, and a captured payload are never logged. Code that handles such a value wraps it in a `Secret`, whose `Debug` and `Display` output never reveals the content.

## Signals and shutdown

`run` installs handlers for SIGINT and SIGTERM. The first one starts a Graceful_Shutdown: the registered hooks run in registration order and the process exits with status 0. A second signal while the hooks run drops them, writes a `warn` entry, and exits with status 130. With a Spool path, `run` registers one hook, `spool`, that finalizes the Spool (see [spooling.md](spooling.md)); without one no hook is registered and a shutdown completes at once.

`run` also handles SIGHUP outside the shutdown signals. It never starts a shutdown. With a Spool path it closes the current Journal_File and starts a new one, and the newer file shows that the signal was handled. Without a Spool path it writes a `debug` entry only. `run` starts the Spool writer right after the CA load; a `StartupError` is logged as `spool writer failed to start` and exits with status 1. The run id comes from 16 bytes of `/dev/urandom`, and a failure to read it exits with status 1.

## Planned settings

None of the settings below exists in the code. A flag or a Config_File key named here is rejected today (an unknown flag by the command-line parser, an unknown key by the Config_File reader). The values and defaults are the designs' and may change before they are built. The page for `relay.*` is [interception.md](interception.md). The `spool.*` settings are built (see above) and are described in [spooling.md](spooling.md).

| Area | Settings | Spec |
|---|---|---|
| Relay | `relay.proxy_listen`, `relay.transparent_listen`, `relay.allow_hosts`, `relay.detect_wait_secs`, `relay.upstream_ca_file`, `relay.upstream_addresses`, `relay.cert_path`, `relay.leaf_cache_entries` | relay |
| Capture | The Redacted_Header_Names list and Content_Decoding switch | http-capture |

The relay design validates its settings in `run` only, so a typo in a relay setting never blocks `ca fingerprint`. A violation exits with status 2 before any CA load or listener starts. A listener that cannot be bound, or an upstream CA file that cannot be read, exits with status 1.
