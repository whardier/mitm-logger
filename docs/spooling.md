# Spooling

| Part | State | Delivered by |
|---|---|---|
| Everything on this page | Designed, not built | [spool](../.kiro/specs/mitm-logger-spool/design.md). `tasks.md` is drafted and no task has started. |
| Real Records fed into the spool | Planned | http-capture, ws-sse, http2 (requirements only) |

**Nothing here exists as code yet.** `mitm-logger run` creates no Spool and accepts no `spool` setting. The `mitm-spool` and `mitm-record` crates are empty placeholders. The design may change before it is built. The sections below follow the [spool design](../.kiro/specs/mitm-logger-spool/design.md), and the rules a Consumer can rely on are in the spool spec's `requirements.md`. The file format is in [record-format.md](record-format.md), and the format rules for writers are in [spool-format.md](../.kiro/steering/project/spool-format.md).

## What the Spool is

The Spool is the on-disk handoff between MITM_Logger and a separate Consumer. The Spool_Writer groups Records into Batches, writes each Batch as one YAML Batch_File, and moves it into the Ready_Area only when the file is complete and flushed. A Consumer reads, ingests, and deletes Batch_Files without coordinating with the proxy. The proxy keeps no ingest state and never reads, moves, or removes a finalized file.

When no Spool path is configured, MITM_Logger runs as a proxy and CA service and writes no Records.

## Layout

```text
<spool>/lock                                              advisory lock, held by the running process
<spool>/tmp/{batch,spill,manifest}_<run>_<counter>.tmp    Staging_Files, one flat directory
<spool>/tmp/check_<run>.tmp                               startup check file
<spool>/ready/<host-dir>/<kind>/<YYYYMMDD>/<HH>/<MM>/<batch-id>.yaml[.zst]
<spool>/ready/<host-dir>/payload/<record-id>_<tag>.bin
<spool>/journal/<YYYYMMDDTHHMMSS.NNNNNNNNNZ>_<pid>.log
```

- `<kind>` is `http`, `ws`, `sse`, or `session`. The path through `<YYYYMMDD>/<HH>/<MM>` is a Time_Bucket, all in UTC and zero-padded.
- `<host-dir>` is the Normalized_Host when it is a Plain_DNS_Name. Any other host becomes an underscore followed by the host bytes, with each byte outside `[a-z0-9.-]` written as an underscore and two lowercase hex digits. So `[::1]` becomes `__5b_3a_3a1_5d`, and the empty host becomes `_`. The mapping is injective and no host byte reaches the file system as itself except `[a-z0-9.-]`. A name longer than 255 bytes fails every Batch of that host.
- One Batch holds the Records of one Batch_Key: each WebSocket connection, each SSE_Stream, each host for HTTP_Records, and each host (or each Session, when configured) for Session_Records.
- Identifiers are built from a 26-character UTC timestamp `YYYYMMDDTHHMMSS.NNNNNNNNNZ`, a generated id (`<32 hex run id>-<16 hex counter>`), and for connections a 20-digit sequence number. The forms are in [spool-format.md](../.kiro/steering/project/spool-format.md). A run id from 16 random bytes makes names unique across restarts.

## Batching

A Batch opens when its first Element is appended. It is finalized by the first trigger that holds:

| Trigger | Setting | Default |
|---|---|---|
| Batching disabled | `spool.batching` | on |
| Element count reaches the Batch_Record_Limit | `spool.batch_record_limit` | 1,000 |
| Uncompressed size reaches the Batch_Byte_Limit | `spool.batch_byte_limit` | 64 MiB |
| The Record ends its Batch_Key | none | |
| Age since the first Element reaches the Batch_Age_Limit | `spool.batch_age_limit` | 60 seconds |

The Batch_Byte_Limit is a finalization trigger, not a limit on what is captured. Capture is unbounded.

The design runs one task per Batch_Key, fed by a dispatcher through an unbounded channel, plus one journal task. The relay never waits for the spool, and one Batch_Key does not queue behind another. Each task finishes a landing before it handles the next Record, which gives each key its rename order. Age is measured on a monotonic clock through the `Clock` Port, so the wall clock does not affect it.

## Atomic landing

A Batch_File is written to a new file in `tmp/`, and nothing for that Batch exists in `ready/` until it is complete. The landing steps for one Batch:

```mermaid
flowchart TD
    A[finish zstd frame, sync_all the tmp file] --> B[append destination to the Landing_Manifest]
    B --> C[read clock: Finalize_Time selects the Time_Bucket]
    C --> D[create missing directories, mode 0700, top down]
    D --> E{rename_no_replace}
    E -->|ok| F[sync the bucket and created directories]
    F --> G[append the Journal_Line, drop the manifest]
    E -->|AlreadyExists| X[fail the Batch]
    E -->|NotFound, up to 3 attempts in total| C
    E -->|other error| X
```

- The move is a same-filesystem no-replace rename, never a copy. It is `renameat2` with `RENAME_NOREPLACE` on Linux and `renamex_np` with `RENAME_EXCL` on macOS. The startup check refuses a Spool whose `tmp` and `ready` are on different filesystems.
- Directories are created one level at a time, never above the Spool path, and an existing directory keeps its mode. If a Consumer removed a directory, the next rename fails with `NotFound`, the writer recreates the directories and retries, at most 3 attempts per Batch_File.
- A failed Batch leaves nothing in the Ready_Area: its Tmp_Area file, its landed Payload_Files, and its Landing_Manifest are removed, and one `error` entry names the Batch_Identifier, the Element count, and the cause. The Records of a failed Batch are not retried or re-queued, and later Records of the same connection keep their own later sequence numbers. A Consumer sees such a gap and handles it.
- After a file has moved into the Ready_Area, MITM_Logger never reads, writes, renames, or deletes it, except for the failure cleanup above and the startup collection below. Only the Consumer removes files and directories from the Ready_Area.

## Time_Buckets and sealing

A Batch_File goes into the Time_Bucket of its Finalize_Time, the clock reading taken just before the rename is issued. The Batch_Open_Time and the Capture_Times of its Records have no effect on the choice. Finalize_Times never decrease within a run.

A Time_Bucket becomes a Sealed_Time_Bucket 5 seconds (the Seal_Grace_Period) after its minute ends. The writer is designed to place no file in a sealed bucket and never to recreate its directory, even after a Consumer removed it. It does this without a separate sealing check: if a clock reading is more than 1 second past the end of the selected minute, the Batch moves to the newer bucket, and each call is assumed to finish within 4 seconds. Together these keep every call within 5 seconds of its bucket's end. The guarantee holds while the clock does not go backwards and no call takes longer than 4 seconds. That lets a Consumer ingest and delete a whole Time_Bucket after the grace period without racing the proxy.

## The journal

Each process run writes its own Journal_Files, named with a sortable start time and the process id. A Journal_Line is the path of one Batch_File relative to the Spool path, which always begins with `ready/`, followed by one LF byte. A Journal_File that the writer closes ends with one Journal_Closing_Line, such as `#closed rotation`. A Consumer can tail the journal and resume where it stopped.

- One journal task owns every append. A line is appended only after the rename and the directory flushes, and only for a Batch that landed.
- The journal is a hint. A file's presence in the Ready_Area, not a journal line, is what makes it complete. The journal is never flushed to stable storage per line, so after a power loss a Batch_File may exist without a line.
- Rotation happens when a file holds at least one line and has reached 64 MiB or one hour of age. It is on by default and can be disabled. SIGHUP closes the current file and starts a new one, so an external tool such as logrotate can take over. Closing a file always means appending its closing line first and creating the new file second.
- The journal records nothing about whether a Consumer read or deleted a file, and MITM_Logger imposes no retention on it.

### How a Consumer knows a journal is final

A Consumer, or an external tool that compresses or moves journals, needs to know when the writer has stopped appending to a Journal_File. The rule is explicit:

- A Journal_File is **final** when the Journal_Directory holds a Journal_File with a later 26-character timestamp in its name, or when the file ends with a Journal_Closing_Line. The writer appends nothing to a final file. Any such file may be read to its end, compressed, moved, or deleted.
- The **newest** Journal_File without a closing line is **not final**. A running process may still append to it, or its process was killed and no later run has started. A later run's new file makes it final.
- The closing line is `#closed ` followed by the reason and an LF byte. The reason is `rotation` (built-in rotation), `sighup` (SIGHUP), or `shutdown` (Graceful_Shutdown). The writer appends it in one write, as the last bytes of the file, before it creates the replacement file. No closing line is written after a kill or a power loss, or to a file the writer replaced after a failed append. If the closing append fails, the writer logs it and goes on, and the newer file alone makes the old one final.
- A line that begins with `#` is never a Journal_Line, so a Consumer skips it. The newest file of a run that was shut down gracefully ends with `#closed shutdown`, which distinguishes a stopped run from an idle one.

**Rename then SIGHUP can race.** A tool such as logrotate renames the current journal and then sends SIGHUP. The writer holds the file open, so until it handles SIGHUP it keeps appending to the renamed file. The rename is therefore not the signal. The closing line, or the existence of a newer Journal_File, is. A tool should compress or move only files that are final, for example by compressing on the next rotation cycle (`delaycompress` in logrotate) or by checking for the closing line first.

An example of a journal closed by built-in rotation, and therefore final:

```text
ready/api.example.com/http/20260101/12/00/20260101T120012.482913706Z_0123456789abcdef0123456789abcdef-0000000000000003.yaml
ready/api.example.com/http/20260101/12/01/20260101T120107.101010101Z_0123456789abcdef0123456789abcdef-0000000000000004.yaml
#closed rotation
```

The rules for readers, with more examples, are in [spool-format.md](../.kiro/steering/project/spool-format.md). This section is designed, not built: it follows Requirement 9 criteria 18 and 19 of the spool spec and the "Journal task" and "Consumer contract for Journal_Files" sections of its design.

A Landing_Manifest, one per Batch in `tmp/`, lists every path the Batch has moved or is about to move into the Ready_Area. The failure cleanup and the startup collection both read it.

## Payload files

A captured payload up to the Inline_Payload_Limit (1 MiB by default) is written inside its Element. A larger payload is kept in a Spill_File while it is captured, and then moved into the host's `payload/` directory as a Payload_File that holds exactly the captured bytes, with no encoding, framing, or compression. The Element holds `{encoding: "file", length, path}` with the path relative to the Spool path. Payload_Files are moved, with their directory flushed, before the Batch_File that references them lands. There is no limit on the size or number of Payload_Files. Removing unwanted large captures is the job of an external process.

## Startup

At startup the Spool_Writer, in order: creates the Spool, `tmp`, `ready`, and `journal` directories with mode 0700 when missing (never a directory above the Spool path); takes the advisory lock on `<spool>/lock` and fails when another process holds it; checks that `tmp` and `ready` share a filesystem; creates and deletes a check file; deletes every Ready_Area file that a Landing_Manifest names; deletes every Staging_File in `tmp/`; and creates the first Journal_File. Staging_Files left by an earlier process are never completed or moved. A startup failure exits with status 1 before any listener starts. The writer does not scan the Ready_Area.

## Durability

The design keeps the Ready_Area valid after an abrupt kill and after a power loss:

- Every file is flushed to stable storage before its rename, with a full sync where a plain flush does not reach the device. On macOS, `std`'s `sync_all` issues `F_FULLFSYNC`.
- After a rename, the Time_Bucket, each directory the landing created, and the parent of the highest one are flushed before the next Batch_File of the same Batch_Key is renamed.
- A Payload_File and its directory are flushed before the Batch_File that references it lands.
- For a connection that is still open when the process is killed, a Record with sequence number n greater than 0 implies that sequence number n minus 1 is present in the same or an earlier Batch_File.
- Startup performs no recovery beyond the collection and the Tmp_Area sweep described above.

After a Graceful_Shutdown, every open Batch is finalized, every Journal_Line of a file this process moved is appended, and the newest Journal_File ends with `#closed shutdown`.

## What a Consumer can rely on

- Every non-directory file in the Ready_Area is a complete Payload_File or a complete Batch_File. A `.yaml.zst` file is one zstd frame that decompresses to one YAML 1.2 stream.
- A Consumer reads with any YAML 1.2 parser and needs no knowledge of MITM_Logger internals. See [record-format.md](record-format.md).
- A Consumer may delete files and directories, and may delete a Time_Bucket after its grace period. MITM_Logger continues whether or not a Consumer runs, however many files accumulate, and recreates a directory that was removed, unless its Time_Bucket is sealed.
- A Consumer must tolerate gaps: a tracking identifier may appear with later sequence numbers and none of the earlier ones, because a Batch failed to write.
- A Consumer ignores trailing bytes without an LF at the end of the newest Journal_File, skips lines that begin with `#`, and treats a Journal_File as final only under the rule in "How a Consumer knows a journal is final".
- Each Record is written once, in one Batch_File, and no Record_Identifier or Batch_Identifier repeats, even after the Consumer deletes the original or the proxy restarts.

## Settings

All settings are planned, with the defaults of the design. None exists in the code today. [configuration.md](configuration.md) lists the settings that exist.

| Setting | Config_File key | Flag | Default |
|---|---|---|---|
| Spool path | `spool.path` | `--spool-path` | none: no spool, no Records |
| Batching | `spool.batching` | `--batching` | `true` |
| Batch_Record_Limit | `spool.batch_record_limit` | `--batch-record-limit` | `1000` |
| Batch_Age_Limit | `spool.batch_age_limit` | `--batch-age-limit` | `60` seconds |
| Batch_Byte_Limit | `spool.batch_byte_limit` | `--batch-byte-limit` | `67108864` |
| Inline_Payload_Limit | `spool.inline_payload_limit` | `--inline-payload-limit` | `1048576` |
| Compression | `spool.compression` | `--compression` | `false` |
| Session batching | `spool.session_batching` | `--session-batching` | `per-host` |
| Journal rotation | `spool.journal_rotation` | `--journal-rotation` | `true` |

## Compression

With compression on, each Batch_File is one zstd frame with an 8 MiB window, no dictionary, and the extension `.yaml.zst`. The encoder flushes after every Element so no written Element stays in memory. A compression failure never falls back to an uncompressed write, and the extension is fixed for a run.
