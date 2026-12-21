---
title: MITM Logger CA and Configuration Conventions
description: "Records the CA file layout and permissions, the flag over Config_File over default rule, setting validation, and the process exit statuses of the mitm-logger binary"
category: project
tags:
inclusion: always
applicableTo:
version: 1.0.0
---

## Core Principle

**The CA is created once, by an explicit command, and is never replaced. Every setting resolves the same way, and every failure maps to one documented exit status.** An operator can then trust one certificate and script the binary without reading its messages.

## RULES

1. You MUST create a CA only in `mitm-logger ca init`. `run`, `ca export`, and `ca fingerprint` never generate, repair, or modify a CA file.
1. You MUST store the CA as the two files `ca-key.pem` and `ca-cert.pem` inside the CA path, which is a directory. The names are the constants `CA_KEY_FILE_NAME` and `CA_CERT_FILE_NAME` in `mitm-ca`.
1. You MUST create the CA directory with mode 0700, the key with mode 0600, and the certificate with mode 0644.
1. You MUST write both files to temporary names, flush them, then link them to their final names without replacing an existing file, the key first and the certificate last. A failure removes only what that call created.
1. You MUST refuse to load a key file that grants any permission to group or other users, and leave its mode unchanged.
1. You MUST NOT pass the CA key to any export, log, or output path. Export functions take certificate bytes only.
1. You MUST render the CA_Fingerprint through the one `CaFingerprint` `Display` implementation, everywhere.
1. You MUST resolve every setting as flag, then Config_File, then default, through `config::resolve`.
1. You MUST give every new setting a Config_File key, a flag, a documented default, and a validation rule, in the same change that adds it (Requirement 5 criterion 2 of the foundation spec).
1. You MUST reject unknown Config_File keys, and MUST report an invalid value as `invalid setting <setting> = "<value>": <reason>`.
1. You MUST finish validation before any CA load or listener starts.
1. You MUST map each failure to the exit status in the table below, and MUST NOT introduce a new status without adding it to the table.
1. You MUST write errors to standard error and results to standard output, and MUST write nothing to standard output on failure.
1. You MUST NOT log a CA private key, a header in the Redacted_Header_Names, or a captured payload. Wrap such values in `Secret`.

## CA File Layout

The default CA path is `<user config dir>/mitm-logger/ca`, where the user config dir is `$XDG_CONFIG_HOME`, or `$HOME/.config` when that is unset or empty.

```text
<ca path>/            mode 0700
  ca-key.pem          mode 0600   private key
  ca-cert.pem         mode 0644   self-signed certificate, valid for 10 years
```

During `ca init`, the temporary files are named `.ca-key.pem.tmp.<pid>` and `.ca-cert.pem.tmp.<pid>` in the same directory, so the final link stays on one filesystem. A stale temporary file from another process is never removed by this call.

`load_ca` reports these states, each with the CA path in the message and no file modified:

- neither file exists, which also names `mitm-logger ca init`
- exactly one file exists
- a file is unreadable or unparsable
- the key does not match the certificate
- the certificate is not valid now
- the key file has group or other permissions

## Configuration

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

The Config_File is read from `--config`, or from `<user config dir>/mitm-logger/config.toml`. A missing file at the default path means no file. A missing file named by `--config` is an error. The `--config`, `--ca-path`, `--log-level`, and `--log-format` flags are accepted before or after any subcommand. A bare `mitm-logger` runs `run`.

Add a later spec's setting to this table in the commit that adds the setting.

## Exit Statuses

| Status | Constant | Meaning |
|---|---|---|
| 0 | `EXIT_SUCCESS` | Success, or Graceful_Shutdown after SIGINT or SIGTERM |
| 1 | `EXIT_FAILURE` | CA error, output error, or any other runtime error |
| 2 | `EXIT_USAGE` | Invalid setting, unreadable or invalid Config_File, or a command-line usage error |
| 130 | `EXIT_INTERRUPTED` | A second SIGINT or SIGTERM during shutdown; the shutdown is abandoned |

`EXIT_SUCCESS`, `EXIT_FAILURE`, and `EXIT_USAGE` are in `crates/mitm-logger/src/commands.rs`. `EXIT_OK` (0) and `EXIT_INTERRUPTED` (130) are in `crates/mitm-logger/src/shutdown.rs`, and `EXIT_OK` has the value of `EXIT_SUCCESS`.

## Simple Examples

### Before/After: Resolving a setting

```rust
// Before: the file silently beats the flag.
let ca_path = file.ca_path.or(flag.ca_path).unwrap_or(default);

// After: crates/mitm-logger/src/config.rs
pub fn resolve<T: Clone>(flag: Option<T>, file: Option<T>, default: T) -> T {
    flag.or(file).unwrap_or(default)
}
```

### Before/After: Writing the CA

```rust
// Before: a rename replaces a CA that another process created in the meantime.
fs.rename(&tmp_key, &paths.key_file).await?;

// After: crates/mitm-ca/src/init.rs
fs.link_no_replace(&tmp_key, &paths.key_file).await?;
fs.link_no_replace(&tmp_cert, &paths.cert_file).await?;
```

### Before/After: Failure status

```rust
// Before: every error exits with 1, so a script cannot tell a typo from a missing CA.
std::process::exit(1);

// After: crates/mitm-logger/src/commands.rs
CommandError::Setting(_) | CommandError::Config(_) => EXIT_USAGE,
```

### Before/After: Missing CA on startup

```text
Before: `mitm-logger run` finds no CA, generates one, and starts. The operator never trusted it.
After:  `mitm-logger run` exits with status 1 and prints the CA path and `mitm-logger ca init`.
```

## Related Documents

- [Crate Map and Denied Crates](crate-map.md) - Which crate owns which part
- [Glossary](glossary.md) - CA, CA_Fingerprint, Config_File, and Graceful_Shutdown
