# Record format

| Part | State | Delivered by |
|---|---|---|
| The YAML 1.2 Batch_File and the Element schema, version 1 (`mitm-spool` `element.rs` and `yaml/`, `mitm-record`) | Built | [spool](../.kiro/specs/mitm-logger-spool/design.md), section "Element schema, version 1" |
| Filling the `http_exchange`, `session_*` keys with real captures | Planned | [http-capture](../.kiro/specs/mitm-logger-http-capture/requirements.md) (requirements only) |
| Filling the `ws_*` and `sse_*` keys | Planned | [ws-sse](../.kiro/specs/mitm-logger-ws-sse/requirements.md) (requirements only) |
| HTTP/2 keys such as `stream_id` and `pushed`: the writer emits them when a Record carries them, and no HTTP/2 capture exists | Planned | [http2](../.kiro/specs/mitm-logger-http2/requirements.md) (requirements only) |

**The writer produces this format, and no running proxy produces it yet.** No Capture_Engine exists, so `mitm-logger run` writes no Batch_File. The `mitm-spool` tests write Batch_Files from synthetic Records and read them back with two independent YAML 1.2 readers. This page is for the authors of a Consumer. The normative schema, with every key, its type, and whether it is required, is in the spool design. The reference Elements, one per kind, are in [spool-format.md](../.kiro/steering/project/spool-format.md), and `crates/mitm-spool/tests/reference_elements.rs` checks that they equal what the code writes, byte for byte. This page summarizes them and does not replace them. A change follows the schema version rule below.

## Reading a Batch_File

A Batch_File is one YAML 1.2 stream in UTF-8 with no byte order mark. The name ends in `.yaml`, or in `.yaml.zst` when compression is on, in which case the file is exactly one zstd frame (RFC 8878). The stream holds one YAML document per Record, in the order the Records were appended, and each document starts with a `---` line.

- Each document's root is a mapping, the Element of one Record.
- No document uses a directive, tag, anchor, alias, flow mapping, or document end marker.
- A standard YAML 1.2 parser reads the file. YAML 1.1 compatibility is not a goal, and a YAML 1.1 reader may resolve a plain scalar differently, which is why strings are always quoted.

## Quoting rules

These rules make the file read the same in every YAML 1.2 parser and keep every captured byte recoverable.

- **Every string is a double-quoted scalar.** That covers header names and values, URLs, identifiers, timestamps, and payloads. Nothing depends on implicit type resolution, so a header value of `null`, `12`, or `~` stays a string.
- **Only these scalars are not quoted:** a plain decimal integer from 0 to 9,007,199,254,740,991, and the plain words `true` and `false`.
- **Escapes are a fixed set.** The double quote, the backslash, U+0000 to U+001F, U+007F to U+009F, U+2028, U+2029, U+FEFF, U+FFFE, and U+FFFF are escaped, and every other character is written as itself. The escapes are the YAML 1.2 ones: `\"`, `\\`, `\0`, `\a`, `\b`, `\t`, `\n`, `\v`, `\f`, `\r`, `\e`, `\N` (U+0085), `\L` (U+2028), `\P` (U+2029), `\xHH` for the other controls, and `\uHHHH` for U+FEFF, U+FFFE, and U+FFFF, with uppercase hex. A parser needs no special handling.
- **Keys are plain lowercase identifiers** of 1 to 64 characters, unique within their mapping, and never `y`, `n`, `yes`, `no`, `on`, `off`, `true`, `false`, or `null`.
- **An absent value is an omitted key.** No Element holds a null. An empty string or an empty sequence means the value was present and empty.
- **Timestamps** have one form, 26 characters: `YYYYMMDDTHHMMSS.NNNNNNNNNZ`, in UTC with nanoseconds.

## Envelope

Every Element starts with these keys, in this order, where a key is present as the table says:

| Key | Type | Meaning |
|---|---|---|
| `kind` | string | One of `http_exchange`, `ws_open`, `ws_message`, `ws_close`, `sse_open`, `sse_event`, `sse_close`, `session_open`, `session_settings`, `session_goaway`, `session_switch`, `session_close` |
| `schema_version` | integer | `1` for this schema |
| `record_id` | string | The Record_Identifier |
| `capture_time` | string | The Capture_Time |
| `session_id` | string | The Session_Identifier, `<32 hex>-<16 hex>` |
| `host` | text | The Normalized_Host |
| `connection_id` | string | In `ws_*` and `sse_*` Elements, and in `session_switch` when the switch is to a connection (written after the kind's own keys there) |
| `sequence` | integer | In `ws_*`, `sse_*`, and `session_*` Elements, not in `http_exchange` |

`http_exchange`, `ws_open`, and `sse_open` Elements then carry `exchange`, the Exchange_Number, as the first key of their kind-specific keys.

`connection_id` identifies one WebSocket connection or SSE_Stream, and `sequence` counts from 0 within it. A Consumer can detect a lost Record from a gap in the sequence. Gaps are expected after a failed write, and the Consumer handles them.

## Byte strings and payloads

A captured byte string that is not a payload (a header name or value, a request target, a reason phrase, the `host`) is written as a string when its bytes are valid UTF-8. Otherwise it is a mapping that labels it:

```yaml
host:
  encoding: "base64"
  data: "/9j/4A=="
```

The `data` decodes, with RFC 4648 section 4 base64 and padding, to exactly the captured bytes. The Normalized_Host can hold any bytes, so `host` may take this form, and an IPv6 host is a plain string with its brackets, such as `"[::1]"`.

A payload (a body, a WebSocket message, an SSE event) is a mapping with a `length` that counts the captured bytes:

| Form | Keys | When |
|---|---|---|
| `utf8` | `encoding`, `length`, `data` | The bytes are valid UTF-8 and at most the Inline_Payload_Limit |
| `base64` | `encoding`, `length`, `data` | Other bytes at most the Inline_Payload_Limit |
| `file` | `encoding`, `length`, `path` | Larger than the Inline_Payload_Limit. `path` is relative to the Spool path, with `/` separators, and names a Payload_File that holds exactly the bytes. |

MITM_Logger never touches a Payload_File after it lands, so removing the Payload_Files that a Batch_File references is the Consumer's job.

## Header fields

Header fields, Trailers, and HTTP/2 settings are sequences in received order, one item per field. A header name is never a mapping key, so order, repeated fields, and the case of names survive:

```yaml
request_headers:
  - name: "Host"
    value: "api.example.com"
  - name: "yes"
    value: "null"
  - name: ""
    value: "12"
```

## Kinds

| Kind | One Record for | Main keys beyond the envelope |
|---|---|---|
| `http_exchange` | One request and its response | `protocol`, `method`, `url`, `request_headers`, `request_body`, `status`, `response_headers`, `response_body`, body decoding flags, `elapsed_ms`, `error`, and for HTTP/2 `stream_id`, `pushed`, `pushed_by_stream_id` |
| `ws_open` | A WebSocket handshake | `url`, `request_headers`, `status`, `response_headers` |
| `ws_message` | One complete Data_Message | `direction`, `opcode`, `payload`, `inflated`, `inflate_failed`, and when decoded, `decoded` and `decoded_format` |
| `ws_close` | The end of a WebSocket connection | `message_count`, `close_frames`, `end_reason` |
| `sse_open` | The start of an SSE_Stream | The response head, `body_codings` |
| `sse_event` | One SSE_Event | `payload` |
| `sse_close` | The end of an SSE_Stream | `event_count`, `trailing`, `late_request_body`, `end_reason` |
| `session_open` | A Session starting | `scheme`, `authority`, `server_name`, `client_alpn`, `server_alpn`, `listener_kind`, `protocol` |
| `session_settings` | An HTTP/2 SETTINGS frame | `direction`, `settings` |
| `session_goaway` | An HTTP/2 GOAWAY frame | `direction`, `last_stream_id`, `error_code`, `debug_data` |
| `session_switch` | A protocol switch | `from_protocol`, `to_protocol` |
| `session_close` | A Session ending | `exchange_count`, `end_reason` |

For `http_exchange`, the keys from `status` through `response_trailers` are all omitted when no response head arrived. A body marked as decoded had its `Content-Encoding` coding (`gzip`, `deflate`, `br`, or `zstd`) removed before it was stored, and `request_body_codings` or `response_body_codings` lists what was removed. Header values in the Redacted_Header_Names are replaced by one fixed Redaction_Marker when redaction is enabled.

## Schema version

`schema_version` is 1. Removing a key, or changing a key's type, meaning, or allowed values in a way an existing Consumer would misread, raises it. Adding an optional key does not, so a Consumer must ignore keys it does not know.

## Identifiers

Every Record_Identifier and Batch_Identifier is built from `[0-9A-Za-z._-]`. A file name sorts by its timestamp first, and the identifier forms are listed in [spool-format.md](../.kiro/steering/project/spool-format.md). The Batch_Identifier of a per-connection Batch_File ends in the sequence number of its first Element, so a byte-wise walk of one connection's files lists its Records in order. [spooling.md](spooling.md) describes where the files land and how to follow the journal.
