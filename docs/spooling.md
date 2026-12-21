# Spooling

| Part | State | Delivered by |
|---|---|---|
| The Spool_Writer: layout, batching, atomic landing, Time_Buckets, the journal, Payload_Files, startup, compression, durability (`mitm-spool`) | Built | [spool](../.kiro/specs/mitm-logger-spool/design.md) |
| Starting the writer in `run`, SIGHUP rotation, the shutdown hook | Built | spool, task 13.2; see "Running with a Spool" below |
| Real Records fed into the spool | Planned | http-capture, ws-sse, http2 (requirements only) |

**The writer is built and nothing feeds it yet.** `mitm-logger run --spool-path <dir>` starts it, creates the Spool, and keeps a Journal_File, but no Capture_Engine exists, so no Batch_File is written by a running proxy. The writer is exercised by the tests of `mitm-spool` with synthetic Records. This page was rewritten from `crates/mitm-spool/src` and the `run` command. The rules a Consumer can rely on are in the spool spec's `requirements.md`. The file format is in [record-format.md](record-format.md), and the format rules for writers are in [spool-format.md](../.kiro/steering/project/spool-format.md).

## Running with a Spool

Run against the debug binary:

```sh
mitm-logger ca init
mitm-logger --spool-path /var/lib/mitm-logger/spool run
```

After the CA load, `run` reads 16 bytes from `/dev/urandom` for the run id, starts the writer with the process id, and logs `spool writer started`. The Spool directory, `lock`, `tmp/`, `ready/`, and `journal/` are created with mode 0700 for directories and 0600 for files, and so is one Journal_File named `<timestamp>_<pid>.log`. The Spool directory itself is created when missing, but its parent is not: a missing parent exits with status 1 and names the parent.

- SIGHUP creates a newer Journal_File, whose name carries a later timestamp. The older file then receives nothing more. The signal is logged at `info` as `SIGHUP received, rotating the journal`. Without a Spool path SIGHUP writes one `debug` entry and nothing else.
- SIGINT or SIGTERM runs the `spool` shutdown hook, which finalizes the open Batches, closes the Journal_File, and releases the lock. The process then exits with status 0 and `tmp/` is empty.
- A second `run` on the same Spool exits with status 1 and `another MITM_Logger process holds the lock of the spool <path>`. A Spool that cannot start exits with status 1 and logs `spool writer failed to start`.
- A Spool value that fails validation exits with status 2 before the CA load. See [configuration.md](configuration.md).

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

One dispatcher task routes each Record to one task per Batch_Key through unbounded channels, and one journal task owns every Journal_File and Landing_Manifest write. `SpoolHandle::append` only sends on a channel, so the relay never waits for the spool, and one Batch_Key does not queue behind another. Each Batch_Key task finishes a landing before it handles the next Record, which gives each key its rename order. Age is measured on a monotonic clock through the `Clock` Port (`Clock::sleep`), so the wall clock does not affect it. A Record that ends its Batch_Key is routed to the key's task, and the dispatcher then forgets the key.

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

A Time_Bucket becomes a Sealed_Time_Bucket 5 seconds (the Seal_Grace_Period) after its minute ends. The writer places no file in a sealed bucket and does not recreate its directory, even after a Consumer removed it, while the conditions below hold. It does this without a separate sealing check (`landing.rs`): a fresh clock reading is taken directly before every directory creation and every rename, and a reading more than 1 second past the end of the selected minute selects the newer bucket. Each call is assumed to finish within 4 seconds. Together these keep every call within 5 seconds of its bucket's end. The guarantee holds while the clock does not go backwards (the writer raises each reading to the latest one it has taken, so its own Finalize_Times never decrease) and no call takes longer than 4 seconds. That lets a Consumer ingest and delete a whole Time_Bucket after the grace period without racing the proxy.

## The journal

Each process run writes its own Journal_Files, named with a sortable start time and the process id. A Journal_Line is the path of one Batch_File relative to the Spool path, followed by one LF byte. A Consumer can tail the journal and resume where it stopped.

- One journal task owns every append. A line is appended only after the rename and the directory flushes, and only for a Batch that landed.
- The journal is a hint. A file's presence in the Ready_Area, not a journal line, is what makes it complete. The journal is never flushed to stable storage per line, so after a power loss a Batch_File may exist without a line.
- Rotation happens when a file holds at least one line and has reached 64 MiB (`ROTATE_BYTES`) or one hour of monotonic age (`ROTATE_AGE`). It is on by default and `spool.journal_rotation = false` disables it. SIGHUP rotation works either way. SIGHUP closes the current file and starts a new one at once, so an external tool such as logrotate can take over. The writer closes the handle of the old file before it creates the new one, so a newer Journal_File shows that the rotation or SIGHUP was handled.
- Each new name carries a timestamp later than every Journal_File name already in the directory and than the writer's own previous one, even when the clock has stepped back (`next_timestamp` adds one nanosecond to the latest). Files are created with mode 0600 and are never flushed to stable storage by the writer.
- The journal records nothing about whether a Consumer read or deleted a file, and MITM_Logger imposes no retention on it.

### How a Consumer knows a journal is final

A Consumer, or an external tool that compresses or moves journals, needs to know when the writer has stopped appending to a Journal_File. The rule is explicit:

- A Journal_File is **final** exactly when the Journal_Directory holds a Journal_File with a later 26-character timestamp in its name. The writer appends only to the newest Journal_File it created, and it creates a newer one only after it has closed the handle of the older one. A final file may be read to its end, compressed, moved, or deleted.
- The **newest** Journal_File is never assumed final. A Consumer cannot tell a running process that is idle from a stopped one, and it does not need to: it reads the lines it has not read and waits for a newer file before it treats the file as done.
- Compare the 26-character timestamp prefix of the names, not the whole names, so that a name an external tool changed (`.log.1`, `.log.gz`) still compares correctly.

**Rename then SIGHUP can race.** A tool such as logrotate renames the current journal and then sends SIGHUP. The writer holds the file open, so until it handles SIGHUP it keeps appending to the renamed file. The rename is therefore not the signal. The existence of a newer Journal_File is: it acknowledges that the writer handled the rotation or SIGHUP and closed the older file's handle. An external tool sends SIGHUP and then waits until a newer Journal_File exists before it compresses, moves, or deletes the older one, or it uses `delaycompress` so that compression happens one cycle later. `copytruncate` is not supported, because the writer keeps appending at its own offset through its open handle. Built-in rotation is on by default and needs no tool.

An example of a journal that is final, because a newer file exists:

```text
ready/api.example.com/http/20260101/12/00/20260101T120012.482913706Z_0123456789abcdef0123456789abcdef-0000000000000003.yaml
ready/api.example.com/http/20260101/12/01/20260101T120107.101010101Z_0123456789abcdef0123456789abcdef-0000000000000004.yaml
```

#### Example: logrotate

The script was run against the built binary: `mitm-logger run --spool-path <dir>` was started, its Journal_File was renamed to `<name>.log.1`, and the script returned 0 once a newer `.log` file appeared, with the `.log.1` file untouched afterward. The `logrotate` stanza was not run, because `logrotate` is not installed on the machine that checked this page, so treat that stanza as untested. The script is POSIX `sh`, passes `sh -n`, and sends SIGHUP to every process named `mitm-logger`, so use it only where one such process runs. It records the newest 26-character timestamp prefix, sends SIGHUP, and polls the Journal_Directory until a newer prefix appears, so the postrotate step ends only when the older file is final.

```sh
#!/bin/sh
# /usr/local/bin/mitm-logger-hup-wait JOURNAL_DIR
dir=$1
newest() {
    ls -1 "$dir" | cut -c1-26 | sort | tail -n 1
}
before=$(newest)
pkill -HUP -x mitm-logger || exit 1
tries=0
while [ "$tries" -lt 30 ]; do
    now=$(newest)
    if [ "$now" != "$before" ]; then
        exit 0
    fi
    tries=$((tries + 1))
    sleep 1
done
exit 1
```

```text
/var/spool/mitm-logger/journal/*.log {
    daily
    rotate 30
    missingok
    notifempty
    compress
    delaycompress
    sharedscripts
    postrotate
        /usr/local/bin/mitm-logger-hup-wait /var/spool/mitm-logger/journal
    endscript
}
```

`delaycompress` leaves the rotated file uncompressed for one cycle, so compression never touches a file the writer could still append to, even without the wait. The wait covers a tool that compresses, moves, or deletes at once.

The rules for readers, with more examples, are in [spool-format.md](../.kiro/steering/project/spool-format.md). This section is built and equals `crates/mitm-spool/src/journal.rs` (the finality rule is Requirement 9 criterion 19 of the spool spec).

A Landing_Manifest, one per Batch in `tmp/` and written by the journal task, lists every path the Batch has moved or is about to move into the Ready_Area, and exists until the Batch's Journal_Line has been appended. The failure cleanup and the startup collection both read it.

## Payload files

A captured payload up to the Inline_Payload_Limit (1 MiB by default) is written inside its Element. A larger payload is kept in a Spill_File while it is captured, and then moved into the host's `payload/` directory as a Payload_File that holds exactly the captured bytes, with no encoding, framing, or compression. The Element holds `{encoding: "file", length, path}` with the path relative to the Spool path. Payload_Files are moved by a no-replace rename, with their directory flushed, before the Element that names them is written, and so before the Batch_File that references them lands. There is no limit on the size or number of Payload_Files. Removing unwanted large captures is the job of an external process.

## Startup

At startup the Spool_Writer, in order: creates the Spool, `tmp`, `ready`, and `journal` directories with mode 0700 when missing (never a directory above the Spool path); takes the advisory lock on `<spool>/lock` and fails when another process holds it; checks that `tmp` and `ready` share a filesystem; creates and deletes a check file; flushes the Spool directory, and its parent when startup created the Spool, so that a power loss cannot revert `tmp`, `ready`, `journal`, or `lock`; deletes every Ready_Area file that a Landing_Manifest names; deletes every Staging_File in `tmp/`, including a Landing_Manifest whose collection failed (the failure is logged, nothing is retried, and a file that could not be deleted stays in the Ready_Area); and creates the first Journal_File. Staging_Files left by an earlier process are never completed or moved. A missing parent of the Spool path, an unavailable lock, a `tmp` and `ready` on different filesystems, and a check file that cannot be written each fail startup. A startup failure exits with status 1 before any listener starts. The writer does not scan the Ready_Area.

## Durability

The writer keeps the Ready_Area valid after an abrupt kill and after a power loss:

- Every file is flushed to stable storage before its rename, with a full sync where a plain flush does not reach the device. On macOS, `std`'s `sync_all` issues `F_FULLFSYNC`.
- After a rename, the Time_Bucket, each directory the landing created, and the parent of the highest one are flushed before the next Batch_File of the same Batch_Key is renamed.
- A Payload_File and its directory are flushed before the Batch_File that references it lands.
- For a connection that is still open when the process is killed, a Record with sequence number n greater than 0 implies that sequence number n minus 1 is present in the same or an earlier Batch_File.
- Startup performs no recovery beyond the collection and the Tmp_Area sweep described above.

After a Graceful_Shutdown, every open Batch is finalized and every Journal_Line of a file this process moved is appended.

## What a Consumer can rely on

- Every non-directory file in the Ready_Area is a complete Payload_File or a complete Batch_File. A `.yaml.zst` file is one zstd frame that decompresses to one YAML 1.2 stream.
- A Consumer reads with any YAML 1.2 parser and needs no knowledge of MITM_Logger internals. See [record-format.md](record-format.md).
- A Consumer may delete files and directories, and may delete a Time_Bucket after its grace period. MITM_Logger continues whether or not a Consumer runs, however many files accumulate, and recreates a directory that was removed, unless its Time_Bucket is sealed.
- A Consumer must tolerate gaps: a tracking identifier may appear with later sequence numbers and none of the earlier ones, because a Batch failed to write.
- A Consumer ignores trailing bytes without an LF at the end of the newest Journal_File and treats a Journal_File as final only under the rule in "How a Consumer knows a journal is final".
- Each Record is written once, in one Batch_File, and no Record_Identifier or Batch_Identifier repeats, even after the Consumer deletes the original or the proxy restarts.

## Settings

All nine settings are built, with these defaults, and are validated by `SpoolConfig::validate` before the CA load. [configuration.md](configuration.md) gives the valid ranges.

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

With compression on, each Batch_File is one zstd frame at level 3 with an 8 MiB window, the content checksum on, no dictionary, and the extension `.yaml.zst`. The encoder flushes after every Element so no written Element stays in memory. A compression failure never falls back to an uncompressed write, and the extension is fixed for a run.
