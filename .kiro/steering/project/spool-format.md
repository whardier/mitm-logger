---
title: MITM Logger Spool Format
description: "States the Spool layout, file and identifier names, the YAML Element rules, the reference Element of every kind, and the schema version rule that the spool and every capture spec follow"
category: project
tags:
inclusion: fileMatch
fileMatchPattern: "crates/mitm-spool/**,crates/mitm-record/**,crates/mitm-capture/**"
applicableTo:
version: 1.1.0
---

## Core Principle

**A Consumer reads the Spool with any YAML parser and no knowledge of MITM_Logger internals, so the format is defined once, here and in the spool spec, and changes only by the schema version rule.** A file in the Ready_Area is complete because it is there. Its Elements mean the same thing in every kind, and the reference Elements below are the shared example that the code, the tests, and later specs agree on.

The normative per-kind key tables are in "Element schema, version 1" of `.kiro/specs/mitm-logger-spool/design.md`. This document holds the rules every writer of the format follows, and the reference Elements. The test `crates/mitm-spool/tests/reference_elements.rs` requires the YAML block below to equal `crates/mitm-spool/tests/fixtures/reference-elements.yaml` byte for byte, and both to equal the emitter's output for the matching Records.

## RULES

1. You MUST write YAML only through the first-party emitter in `mitm-spool::yaml`. You MUST NOT add a YAML library outside `[dev-dependencies]` (Requirement 2 criterion 5 of the foundation spec).
1. You MUST write every string as a double-quoted scalar with exactly the escapes of Requirement 5 criterion 4 of the spool spec, every key as a plain lowercase identifier of 1 to 64 characters that is not `y`, `n`, `yes`, `no`, `on`, `off`, `true`, `false`, or `null`, and every other scalar as a plain decimal integer from 0 to 9,007,199,254,740,991 or as `true` or `false`.
1. You MUST begin every Element with the envelope keys `kind`, `schema_version`, `record_id`, `capture_time`, `session_id`, and `host`, followed by `connection_id` and `sequence` for `ws_*` and `sse_*` kinds, `sequence` for `session_*` kinds, and `exchange` where the Element carries an Exchange_Number. You MUST NOT reuse an envelope key name with another meaning.
1. You MUST write header fields, Trailers, and HTTP/2 settings as sequences in received order, one item per field, never as a mapping keyed by name.
1. You MUST write a header name and a header value only as double-quoted string values of the `name` and `value` entries of a sequence item, and MUST NOT use a header name as a mapping key. The key rules (plain lowercase identifiers that are not `y`, `n`, `yes`, `no`, `on`, `off`, `true`, `false`, or `null`) then never apply to header names, and a header named `yes`, `null`, `y`, `on`, `~`, `0o17`, `12`, or `.inf`, an empty name, or a name with non-ASCII or binary bytes round-trips verbatim.
1. You MUST write a captured byte string that is not a payload, and the `host` envelope value, as a string when it is valid UTF-8, and otherwise as `{encoding: "base64", data: ...}`. You MUST write a payload as `{encoding, length, data}` with `utf8` or `base64`, or as `{encoding: "file", length, path}` when it is larger than the Inline_Payload_Limit.
1. You MUST omit a key whose value is absent, and MUST NOT write a null. An empty string or empty sequence means the value was present and empty.
1. You MUST add a new key, or a new kind, to the schema tables of the spool spec's design.md and to the reference Elements here in the same change that writes it, with a reference Element that shows it.
1. You MUST raise `schema_version` when you remove a key or change a key's type, meaning, or allowed values in a way an existing Consumer would misread. You MUST NOT raise it for a change that only adds an optional key.
1. You MUST form Record_Identifiers, Batch_Identifiers, and timestamps only through `mitm-record` (`record_identifier`, `SpoolTimestamp`), and generated ids only from the run's one `IdGenerator`.
1. You MUST write only Journal_Lines and, as the last line of a Journal_File that you close, one Journal_Closing_Line (`#closed rotation`, `#closed sighup`, or `#closed shutdown`, plus LF) to a Journal_File, MUST append the closing line before you create the replacement file, and MUST append nothing to a file after its closing line or after its replacement exists (Requirement 9 criteria 18 and 19 of the spool spec).
1. You MUST place a file in the Ready_Area only by `rename_no_replace` from a Staging_File in the Tmp_Area, after it is complete and flushed, and after its path is in the Batch's Landing_Manifest. You MUST NOT create, append to, or list anything in the Ready_Area otherwise.

## Spool Layout

```text
<spool>/lock                                              advisory lock, held by the running process
<spool>/tmp/{batch,spill,manifest}_<run>_<counter>.tmp    Staging_Files, flat
<spool>/tmp/check_<run>.tmp                               startup check file
<spool>/ready/<host-dir>/<kind>/<YYYYMMDD>/<HH>/<MM>/<batch-id>.yaml[.zst]
<spool>/ready/<host-dir>/payload/<record-id>_<tag>.bin
<spool>/journal/<YYYYMMDDTHHMMSS.NNNNNNNNNZ>_<pid>.log
```

`<kind>` is `http`, `ws`, `sse`, or `session`. `<host-dir>` is the Normalized_Host when it is a Plain_DNS_Name, and otherwise `_` followed by the host with each byte outside `[a-z0-9.-]` written as `_` and two lowercase hex digits, so `[::1]` becomes `__5b_3a_3a1_5d` and the empty host becomes `_`. A Journal_Line is a Batch_File path relative to the Spool path plus one LF, and always begins with `ready/`. A Journal_File may end with one Journal_Closing_Line, described in "Journal Files".

## Identifiers

`T` is the 26-character UTC timestamp `YYYYMMDDTHHMMSS.NNNNNNNNNZ`, `G` a generated id `<32 lowercase hex>-<16 lowercase hex>`, and `S` a sequence number in 20 zero-padded digits.

| Identifier | Form |
|---|---|
| HTTP_Record | `T_G`: Capture_Time and exchange id |
| HTTP Batch, per-host Session Batch | `T_G`: Batch_Open_Time and a new id |
| WS_Record | `T_G_S_tag`, tag `open`, `c2s`, `s2c`, or `close` |
| SSE_Record | `T_G_S_tag`, tag `open`, `event`, or `close` |
| Session_Record | `T_G_S_tag`, tag `open`, `settings`, `goaway`, `switch`, or `close` |
| WS, SSE, per-session Session Batch | `T_G_S`: Batch_Open_Time, the connection or Session id, and the first Element's sequence number |
| Payload_File | `<Record_Identifier>_<tag>.bin` |

## Journal Files

A Journal_File lists, one per line, the Batch_Files that a run moved into the Ready_Area. It is a hint: a file in the Ready_Area is complete because it is there, whether or not a Journal_Line names it.

### Reading rules for a Consumer

1. Read the file line by line. Ignore trailing bytes that no LF follows.
1. Skip every line that begins with `#`. Treat every other line as a Journal_Line, a path relative to the Spool path that begins with `ready/`.
1. A Journal_File is **final** when the Journal_Directory holds a Journal_File with a later 26-character timestamp (compare the timestamp prefix of the names), or when the file ends with a Journal_Closing_Line. The Spool_Writer appends nothing to a final file, so a Consumer or an external tool such as logrotate may read it to the end, compress it, move it, or delete it.
1. The newest Journal_File without a closing line is **not final**: a running process may still append to it, or its process died and no later run has started. It becomes final when a later run creates its own file.
1. A rename never makes a file final. The writer holds its file open and keeps appending to it under whatever name an external tool gave it until it handles SIGHUP, so "rename, then SIGHUP" races. Wait for the closing line or the newer file, and compress or move only files that are final (for logrotate, run the compression on the next cycle with `delaycompress`).

### The closing line

| Event that closes the file | Closing line |
|---|---|
| Built-in rotation (64 MiB or one hour) | `#closed rotation` |
| SIGHUP | `#closed sighup` |
| Graceful_Shutdown | `#closed shutdown` |

Each is the byte string `#closed `, the reason, and one LF byte, appended in a single write as the last bytes of the file, before the replacement file is created. There is none after an abrupt termination or a power loss (the next run's new file makes the old one final), and none in a file the writer replaced after a failed append. If the closing append fails, the writer logs it and goes on, so a file can be final by the newer file alone. The newest file of a run that was shut down gracefully ends with `#closed shutdown`, which tells a Consumer a stopped run from an idle one.

### Examples

A file closed by built-in rotation. A newer file with a later timestamp exists.

```text
ready/api.example.com/http/20260101/12/00/20260101T120012.482913706Z_0123456789abcdef0123456789abcdef-0000000000000003.yaml
ready/api.example.com/http/20260101/12/01/20260101T120107.101010101Z_0123456789abcdef0123456789abcdef-0000000000000004.yaml
#closed rotation
```

A newest file of a gracefully stopped run. It is final, and so is every earlier file.

```text
ready/api.example.com/http/20260101/13/05/20260101T130512.000000001Z_0123456789abcdef0123456789abcdef-0000000000000009.yaml
#closed shutdown
```

A newest file with no closing line. It is not final, whether the run is live, idle, or killed.

```text
ready/api.example.com/http/20260101/14/00/20260101T140003.555555555Z_fedcba9876543210fedcba9876543210-0000000000000001.yaml
```

A killed run can leave a last fragment such as `#clos` or half a path with no LF. A Consumer ignores it.

## Reference Elements

```yaml
---
kind: "http_exchange"
schema_version: 1
record_id: "20260321T141507.123456789Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000003"
capture_time: "20260321T141507.123456789Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
exchange: 2
protocol: "HTTP/1.1"
method: "POST"
url: "https://api.example.com/v1/items?limit=2"
request_headers:
  - name: "Host"
    value: "api.example.com"
  - name: "Content-Type"
    value: "application/json"
  - name: "X-Thumbnail"
    value:
      encoding: "base64"
      data: "/9j/4A=="
  - name: "yes"
    value: "null"
  - name: "0o17"
    value: "~"
  - name: ""
    value: "12"
request_body:
  encoding: "utf8"
  length: 17
  data: "{\"name\":\"widget\"}"
request_body_decoded: false
request_trailers:
  - name: "X-Request-Digest"
    value: "sha-256=abc"
interim_responses:
  - status: 100
    headers: []
status: 201
reason: "Created"
response_headers:
  - name: "Content-Type"
    value: "application/json"
  - name: "Content-Encoding"
    value: "gzip"
response_body:
  encoding: "file"
  length: 5242880
  path: "ready/api.example.com/payload/20260321T141507.123456789Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000003_res.bin"
response_body_decoded: true
response_body_codings:
  - "gzip"
elapsed_ms: 48
---
kind: "ws_open"
schema_version: 1
record_id: "20260321T141510.000100000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005_00000000000000000000_open"
capture_time: "20260321T141510.000100000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005"
sequence: 0
exchange: 4
url: "https://api.example.com/socket"
request_headers:
  - name: "Upgrade"
    value: "websocket"
  - name: "Sec-WebSocket-Key"
    value: "dGhlIHNhbXBsZSBub25jZQ=="
status: 101
response_headers:
  - name: "Upgrade"
    value: "websocket"
  - name: "Sec-WebSocket-Accept"
    value: "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
---
kind: "ws_message"
schema_version: 1
record_id: "20260321T141511.250000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005_00000000000000000001_c2s"
capture_time: "20260321T141511.250000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005"
sequence: 1
direction: "c2s"
opcode: "binary"
payload:
  encoding: "base64"
  length: 25
  data: "H4sIAAAAAAAC/8tIzcnJBwCGphA2BQAAAA=="
inflated: false
inflate_failed: false
decoded:
  encoding: "utf8"
  length: 5
  data: "hello"
decoded_format: "gzip"
---
kind: "ws_close"
schema_version: 1
record_id: "20260321T141530.500000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005_00000000000000000002_close"
capture_time: "20260321T141530.500000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005"
sequence: 2
message_count: 1
close_frames:
  - peer: "client"
    code: 1000
    reason: "bye"
  - peer: "server"
    code: 1000
end_reason: "close_frame"
---
kind: "sse_open"
schema_version: 1
record_id: "20260321T141512.000000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000007_00000000000000000000_open"
capture_time: "20260321T141512.000000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000007"
sequence: 0
exchange: 5
protocol: "HTTP/1.1"
method: "GET"
url: "https://api.example.com/events"
request_headers:
  - name: "Accept"
    value: "text/event-stream"
request_body:
  encoding: "utf8"
  length: 0
  data: ""
status: 200
reason: "OK"
response_headers:
  - name: "Content-Type"
    value: "text/event-stream"
  - name: "Content-Encoding"
    value: "gzip"
body_codings:
  - "gzip"
---
kind: "sse_event"
schema_version: 1
record_id: "20260321T141513.750000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000007_00000000000000000001_event"
capture_time: "20260321T141513.750000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000007"
sequence: 1
payload:
  encoding: "utf8"
  length: 13
  data: "data: hello\n\n"
---
kind: "sse_close"
schema_version: 1
record_id: "20260321T141520.000000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000007_00000000000000000002_close"
capture_time: "20260321T141520.000000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000007"
sequence: 2
event_count: 1
trailing:
  encoding: "utf8"
  length: 0
  data: ""
late_request_body:
  encoding: "utf8"
  length: 0
  data: ""
end_reason: "normal_end"
---
kind: "session_open"
schema_version: 1
record_id: "20260321T141500.000000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001_00000000000000000000_open"
capture_time: "20260321T141500.000000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
sequence: 0
scheme: "https"
authority: "api.example.com:443"
server_name: "api.example.com"
client_alpn:
  - "h2"
  - "http/1.1"
server_alpn: "http/1.1"
listener_kind: "transparent"
listener_address: "127.0.0.1:443"
protocol: "HTTP/1.x"
---
kind: "session_settings"
schema_version: 1
record_id: "20260321T150000.100000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-000000000000000b_00000000000000000001_settings"
capture_time: "20260321T150000.100000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-000000000000000b"
host: "api.example.com"
sequence: 1
direction: "s2c"
settings:
  - id: 1
    value: 4096
  - id: 255
    value: 7
---
kind: "session_goaway"
schema_version: 1
record_id: "20260321T150030.000000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-000000000000000b_00000000000000000002_goaway"
capture_time: "20260321T150030.000000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-000000000000000b"
host: "api.example.com"
sequence: 2
direction: "s2c"
last_stream_id: 7
error_code: 0
debug_data: "graceful shutdown"
---
kind: "session_switch"
schema_version: 1
record_id: "20260321T141510.020000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001_00000000000000000001_switch"
capture_time: "20260321T141510.020000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
sequence: 1
from_protocol: "HTTP/1.x"
to_protocol: "WebSocket"
connection_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000005"
---
kind: "session_close"
schema_version: 1
record_id: "20260321T141535.000000000Z_5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001_00000000000000000002_close"
capture_time: "20260321T141535.000000000Z"
session_id: "5f3a9c1e7b2d4806a1c3e5f70b9d2c48-0000000000000001"
host: "api.example.com"
sequence: 2
exchange_count: 6
end_reason: "upstream_closed"
```

## Simple Examples

### Before/After: A header list

```yaml
# Before: a mapping keyed by name loses order, repeats, and case.
request_headers:
  cookie: "b=2"

# After: one item per field, in received order.
request_headers:
  - name: "Cookie"
    value: "a=1"
  - name: "cookie"
    value: "b=2"
```

### Before/After: A plain scalar that the YAML 1.2 core schema resolves

```yaml
# Before: the YAML 1.2 core schema reads `null` and `~` as null, `true` as a boolean,
# `0o17` as an octal integer, `.inf` as a float, and `12` as an integer.
note: null
tilde: ~
flag: true
mode: 0o17
limit: .inf
code: 12

# After: strings are always double-quoted, so every parser reads strings.
note: "null"
tilde: "~"
flag: "true"
mode: "0o17"
limit: ".inf"
code: "12"
```

Header names get the same protection by position: they are string values (`name: "yes"`), never keys, so any word that YAML 1.2 reads as a plain scalar is safe as a header name.

The format is YAML 1.2 and YAML 1.1 compatibility is not a goal. The writer emits no `%YAML` directive (Requirement 5 criterion 1 of the spool spec), so a Consumer uses a parser that defaults to YAML 1.2.

### Before/After: An absent value

```yaml
# Before: a null forces every Consumer to handle two kinds of "missing".
status: null

# After: the key is omitted. A failed exchange with no response has no `status` key,
# and no other response key either.
```

### Before/After: Deciding that a journal can be compressed

```text
Before: logrotate renames the current journal and compresses it at once. The proxy has not handled
        SIGHUP yet, appends two more lines to the renamed file, and the compressed copy misses them.
After:  the tool checks that the file ends with `#closed sighup` (or that a journal with a later
        timestamp exists) before it compresses, or compresses on the next cycle.
```

### Before/After: Adding a key

```text
Before: the http2 spec writes `stream_id` into HTTP_Records and raises schema_version to 2.
After:  `stream_id` is an optional key, so schema_version stays 1, and the key is added to the
        http_exchange table of the spool design and shown in a reference Element here.
```

## What This Prevents

- **Parsers disagreeing** about whether a value is a string, a boolean, or a number.
- **Lost header order and repeats** from mappings keyed by name.
- **Half-written files** reaching a Consumer.
- **Compressing or deleting a journal** that the proxy is still appending to.
- **Silent format drift** between the code, the tests, and later specs.
- **Consumer breakage** from an incompatible change without a schema version bump.

## Related Documents

- [Glossary](glossary.md) - Record, Element, Batch_File, Payload_File, Landing_Manifest, Journal_File, and the other spool terms
- [Crate Map and Denied Crates](crate-map.md) - Where `mitm-record` and `mitm-spool` sit
- [Spec Execution and Evolution](spec-execution.md) - The spool owns the Record model and schema, and capture specs add their keys here
- [CA and Configuration Conventions](ca-and-configuration.md) - Where the spool settings are listed once they exist in code
