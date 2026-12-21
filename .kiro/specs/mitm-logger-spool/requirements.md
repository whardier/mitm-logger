# Requirements Document

## Introduction

This spec delivers the spool: the directory layout and identifiers, atomic staging and finalization, time buckets and sealing, batching, the YAML batch file format and its schema, compression, payload files for large payloads, the finalize journal, and durability. It defines the Record model and the file schema that the capture specs fill, and it is built and tested with synthetic Records, without any network traffic.

This spec builds on the foundation spec.

The system overview and the order of the specs are in `.kiro/steering/project/overview.md`. A cross-reference to another spec names it, as in "Requirement 2 criterion 4 of the spool spec", where the spec named X is `.kiro/specs/mitm-logger-X`.

## Glossary

Every term written with capitals and underscores, such as Passive_Parser or Batch_File, is defined once for all specs of this project in `.kiro/steering/project/glossary.md`. This spec introduces no term outside that glossary.

## Requirements

### Requirement 1: Spool directory layout and identifiers

**User Story:** As an ingest author, I want a predictable, bounded, sortable directory layout grouped by host, record kind, and minute, so that I can scan one host and time range without listing the whole Spool and remove ingested records efficiently.

#### Acceptance Criteria

1. THE Spool_Writer SHALL create directly under the Spool path only the Tmp_Area named "tmp", the Ready_Area root named "ready", the Journal_Directory named "journal", and the advisory lock file of Requirement 2 criterion 15.
2. THE MITM_Logger SHALL create every Staging_File directly in the Tmp_Area and SHALL create no subdirectory there.
3. THE Spool_Writer SHALL create in the Ready_Area root only Host_Directories, in each Host_Directory only Kind_Directories and the Payload_Directory, in each Kind_Directory only day directories named YYYYMMDD, in each day directory only hour directories named HH (00 to 23), and in each hour directory only Time_Buckets named MM (00 to 59), all in UTC and zero-padded to full width.
4. THE Spool_Writer SHALL place Batch_Files only in Time_Buckets: HTTP_Records under "http", WS_Records under "ws", SSE_Records under "sse", and Session_Records under "session" of the Host_Directory of the Records' Normalized_Host, regardless of URL scheme.
5. THE Spool_Writer SHALL use one Host_Directory for every Batch_File whose Records have the same Normalized_Host, including Records of connections to different ports of that host, while the URLs recorded keep their port.
6. WHEN a Record's Normalized_Host is a Plain_DNS_Name, THE Spool_Writer SHALL use it byte for byte as the Host_Directory name.
7. WHEN a Record's Normalized_Host is not a Plain_DNS_Name, THE Spool_Writer SHALL use an underscore followed by the host with every byte outside `[a-z0-9.-]` escaped as an underscore and two lowercase hexadecimal digits, which is never a Plain_DNS_Name and is at most 255 bytes whenever the host is at most 64 bytes.
8. THE Spool_Writer SHALL form every Host_Directory name only from lowercase ASCII letters, digits, period, hyphen, and underscore, with a length of 1 to 255 bytes and a value other than "." and "..", and SHALL map each Normalized_Host to its name deterministically and injectively, so that no Normalized_Host causes a write outside the Ready_Area.
9. IF the encoded Host_Directory name of a Normalized_Host would exceed 255 bytes, THEN THE Spool_Writer SHALL create no directory for it and SHALL handle each Batch of its Records as a failed write under Requirement 2 criterion 4.
10. THE Spool_Writer SHALL name each Batch_File as its Batch_Identifier followed by ".yaml", or ".yaml.zst" where compression is enabled, using the same extension for every Batch_File of one run, only ASCII letters, digits, period, hyphen, and underscore, underscore only as the separator between Batch_Identifier components, and at most 255 bytes.
11. THE Spool_Writer SHALL give each Record a Record_Identifier and each Batch a Batch_Identifier that differs from every other one that MITM_Logger has written or attempted to write to the same Spool path, including when compared without regard to ASCII letter case, across all Host_Directories and Time_Buckets, concurrent connections, earlier runs, and Batch_Files that a Consumer has since removed.
12. THE Spool_Writer SHALL begin each Record_Identifier with the Record's Capture_Time and each Batch_Identifier with the Batch_Open_Time, each as a 26-character UTC timestamp `YYYYMMDDTHHMMSS.NNNNNNNNNZ` with zero-padded fields and nine digits of nanoseconds.
13. THE Spool_Writer SHALL form each HTTP_Record's Record_Identifier as the Capture_Time, an underscore, and an identifier unique to the exchange, and each HTTP Batch_Identifier and per-host Session Batch_Identifier as the Batch_Open_Time, an underscore, and an identifier unique to the Batch across all runs on the same Spool path.
14. THE Spool_Writer SHALL form each WS_Record's and SSE_Record's Record_Identifier from, in order and separated by underscores, the Record's Capture_Time, the Connection_Identifier, the sequence number zero-padded to 20 digits, and an event tag ("open", "c2s", "s2c", or "close" for a WS_Record; "open", "event", or "close" for an SSE_Record), and each Session_Record's Record_Identifier likewise with the Session_Identifier, its own sequence number, and the tag "open", "settings", "goaway", "switch", or "close".
15. THE Spool_Writer SHALL form the Batch_Identifier of each Batch of a WebSocket connection, an SSE_Stream, or (where per-session Session batching is configured) a Session from, in order and separated by underscores, the Batch_Open_Time, the Connection_Identifier or Session_Identifier, and the sequence number of the Batch's first Element zero-padded to 20 digits.
16. THE MITM_Logger SHALL generate Session_Identifiers, Connection_Identifiers, exchange identifiers, and per-host Batch_Identifier suffixes as a 128-bit random run identifier drawn once per process start, a hyphen, and a per-run 64-bit counter, using lowercase characters only.
17. THE Spool_Writer SHALL form each Record_Identifier only from ASCII letters, digits, period, hyphen, and underscore, so that splitting it at each underscore yields its components.
18. WHEN the Spool_Writer has selected the destination Time_Bucket for a Batch_File, THE Spool_Writer SHALL, before issuing the rename, create each missing directory on the destination path with owner read, write, and execute permission only, SHALL treat a directory that another write or a Consumer creates concurrently as already existing, and SHALL leave the permissions of existing directories unchanged.
19. WHEN MITM_Logger creates a Batch_File or Spill_File in the Tmp_Area, THE MITM_Logger SHALL create it with owner read and write permission only, and SHALL preserve the permissions through the move into the Ready_Area.

### Requirement 2: Atomic finalization and no ingest state

**User Story:** As an ingest author, I want to see only complete files in the ready area and to consume them without coordinating with the proxy, so that I never read a half-written file and the proxy never depends on my progress.

#### Acceptance Criteria

1. THE Spool_Writer SHALL write each Batch to its own new file in the Tmp_Area with a unique name, and SHALL create or modify no file in the Ready_Area for that Batch before the file is complete and closed.
2. WHEN a Batch has been finalized and all bytes of its Batch_File have been written to its Tmp_Area file and the file has been closed, THE Spool_Writer SHALL move the file into the Batch's Time_Bucket only by a same-filesystem no-replace rename and never by copying.
3. IF a file with the destination name already exists in the destination Time_Bucket, THEN THE Spool_Writer SHALL leave the existing file unchanged and handle the new Batch as a failed rename under criterion 4.
4. IF serializing, compressing, writing, closing, creating a directory for, or renaming a Batch_File fails, including a cross-device rename error and a rename whose retries are exhausted, THEN THE Spool_Writer SHALL leave no file for that Batch in the Ready_Area, delete that Batch's Tmp_Area file if one exists, write a log entry with the Batch_Identifier, the number of Elements, and the cause, place none of that Batch's Records in another Batch, and continue with later Batches without interrupting proxied connections.
5. IF a rename fails because a directory on the destination path is missing, including one that a Consumer removed, THEN THE Spool_Writer SHALL recreate the missing directories and retry, making at most 3 rename attempts in total for that Batch_File, counting attempts made before a change of Time_Bucket.
6. WHEN the Spool_Writer has moved a Batch_File into the Ready_Area, THE Spool_Writer SHALL perform no further write, append, truncate, rename, read, permission change, or delete on that file or on any Payload_File that its Elements reference, except the deletions of Requirement 9 criteria 11 and 13.
7. THE MITM_Logger SHALL NOT delete or rename any directory in the Ready_Area, including empty Time_Buckets, so that, apart from the file deletions of Requirement 8 criteria 6 and 7 and Requirement 9 criteria 11 and 13, only the Consumer removes files and directories from the Ready_Area.
8. THE MITM_Logger SHALL write no file, log entry, or endpoint response stating whether a Consumer has read, moved, or deleted a Batch_File, and SHALL accept no acknowledgement of consumption.
9. THE MITM_Logger SHALL continue intercepting connections and writing Batch_Files whether or not a Consumer is running and regardless of how many Batch_Files the Ready_Area contains.
10. THE Spool_Writer SHALL write exactly one Element per Record in exactly one Batch_File, unless the Batch's write fails, and SHALL never write another Element with the same Record_Identifier or another Batch_File with the same Batch_Identifier, including after a Consumer deletes the original file and after a restart.
11. WHEN MITM_Logger starts, THE Spool_Writer SHALL, before accepting any proxy connection, create whichever of the Spool, Tmp_Area, Ready_Area root, and Journal_Directory is missing with owner read, write, and execute permission only, create no missing directory above the Spool path, and leave every existing file and directory unmodified except for the Tmp_Area cleanup of criterion 14.
12. WHEN MITM_Logger starts, THE Spool_Writer SHALL verify that the Tmp_Area and the Ready_Area root are on the same filesystem, and IF they are not, THEN THE MITM_Logger SHALL log the mismatched directories, write no Batch_File, and exit with a non-zero status without accepting any connection.
13. IF, during startup, any of the Spool, Tmp_Area, Ready_Area root, and Journal_Directory exists but is not a directory, or cannot be created, or the Spool_Writer cannot create and delete its startup check file in the Tmp_Area, THEN THE MITM_Logger SHALL log the path and the cause and exit with a non-zero status without accepting any connection.
14. WHEN MITM_Logger starts and holds the lock of criterion 15, THE Spool_Writer SHALL, after the collection of Requirement 9 criterion 13, treat every Staging_File in the Tmp_Area as abandoned by an earlier process and no longer valid, SHALL NOT move any of them into the Ready_Area, complete them, or read Records from them, SHALL delete each of them before accepting any connection, and SHALL leave unchanged every file whose name does not have the form of a Staging_File.
15. IF another running MITM_Logger process is using the same Spool path when MITM_Logger starts, THEN THE MITM_Logger SHALL log the Spool path and exit with a non-zero status without creating, modifying, or deleting any file in the Spool.
16. THE Spool_Writer SHALL create nothing in the Spool other than the Tmp_Area, the Ready_Area and its Host_Directories, Kind_Directories, day, hour, and Time_Bucket directories, Payload_Directories, Staging_Files, finalized Batch_Files, Payload_Files, the Journal_Directory, Journal_Files, and a single advisory lock file for criterion 15.
17. WHERE the Spool path is not configured, THE MITM_Logger SHALL run as a proxy and CA service and write no Records.
18. THE MITM_Logger SHALL NOT retry, re-queue, or re-create the Records of a Batch whose write failed or a Record dropped under Requirement 5 criterion 7 of the http-capture spec, and SHALL write later Records of the same Session, WebSocket connection, and SSE_Stream with their own identifiers and their own later Exchange_Numbers and sequence numbers, so that a tracking identifier may appear in the Ready_Area with later numbers and none of the earlier ones. Detecting and handling such gaps is the Consumer's responsibility.

### Requirement 3: Time bucket finalization and sealing

**User Story:** As an ingest author, I want each minute's Time_Bucket to stop receiving files a few seconds after the minute ends, so that I can ingest and delete a whole Time_Bucket without racing MITM Logger.

#### Acceptance Criteria

1. WHEN the Spool_Writer moves a Batch_File into the Ready_Area, THE Spool_Writer SHALL place it in the Time_Bucket whose UTC minute contains the Finalize_Time that applies when the successful rename is issued, and the Batch_Open_Time and the Capture_Times of its Records SHALL have no effect on the choice, which SHALL NOT change the Batch_Identifier, file name, or content (for example Finalize_Times of 14:05:59.999999999, 14:06:00.000000000, and 00:00:00.000000000 on the next day select 14/05, 14/06, and 00/00 respectively).
2. WHEN the Spool_Writer is about to issue a directory-creation or rename call on a Batch_File's destination path, including each retry, THE Spool_Writer SHALL take one clock port reading after the Batch_File is closed, with no other clock or filesystem Port call for that Batch between that reading and the call, and SHALL use the Batch's first such reading, adjusted under criterion 3, as its Finalize_Time.
3. IF a clock reading is earlier than the latest Finalize_Time already taken for any Batch in the current run, THEN THE Spool_Writer SHALL use that latest Finalize_Time instead, so that Finalize_Times are non-decreasing within a run, and the first Finalize_Time of a run SHALL equal the clock reading unchanged.
4. IF a later clock reading for a Batch, as adjusted, is more than 1 second after the end of the UTC minute of the Time_Bucket currently selected for it, THEN THE Spool_Writer SHALL use that reading as the new Finalize_Time and send the pending call and every later call for that Batch to the Time_Bucket it selects, counting earlier rename attempts toward the limit in Requirement 2 criterion 5 and not counting the change as an attempt.
5. WHILE the Time_Bucket is a Sealed_Time_Bucket, the system clock has not returned a time earlier than a time it returned before since the end of that Time_Bucket's minute (including across restarts), and each directory-creation and rename call completes within 4 seconds of its clock reading, THE Spool_Writer SHALL place no Batch_File in that Time_Bucket and SHALL NOT create or recreate its directory, including after a Consumer removed it.
6. WHILE the clock and call-completion conditions of criterion 5 hold, THE Spool_Writer SHALL NOT create or recreate an hour directory later than the Seal_Grace_Period after the end of its UTC hour, nor a day directory later than the Seal_Grace_Period after the end of its UTC day.

### Requirement 4: Record batching

**User Story:** As an operator, I want records grouped into batch files that close at a record limit or an age limit, whichever comes first, so that the spool uses few inodes while each record still reaches the ready area within a bounded time.

#### Acceptance Criteria

1. THE Spool_Writer SHALL append each Record, as one Element, to the open Batch of its Batch_Key in the order the Capture_Engine produced the Records, and SHALL open a new Batch when the Batch_Key has none, so that each Batch_Key has at most one open Batch.
2. WHEN the number of Elements in an open Batch reaches the Batch_Record_Limit, THE Spool_Writer SHALL finalize the Batch.
3. WHEN the Batch_Age_Limit has elapsed since the first Element was appended to an open Batch, THE Spool_Writer SHALL finalize it even when no further Element arrives, measuring the time through the clock port as elapsed time that system clock changes do not affect.
4. WHEN the close Record of a WebSocket connection, SSE_Stream, or (where per-session Session batching is configured) Session has been appended to its Batch, THE Spool_Writer SHALL finalize that Batch.
5. WHEN a Graceful_Shutdown begins, THE Spool_Writer SHALL append every Record already produced or produced during shutdown, finalize every open Batch, and complete the rename of every finalized Batch_File into the Ready_Area, or fail that Batch under Requirement 2 criterion 4, before MITM_Logger exits.
6. THE Spool_Writer SHALL finalize each Batch at the first occurrence of any of criteria 2 to 5, 8, and 13, SHALL NOT finalize it earlier, and SHALL append no Element after finalizing it.
7. THE Spool_Writer SHALL complete the rename of each Batch_File of a Batch_Key, or fail it, before issuing the rename of the next Batch_File of that Batch_Key, and SHALL NOT take the first clock reading of Requirement 3 criterion 2 for that next Batch_File until then, so that the Time_Buckets of one Batch_Key's Batch_Files are non-decreasing in the order the Batches were opened.
8. WHERE batching is disabled, WHEN the first Element is appended to a Batch, THE Spool_Writer SHALL finalize that Batch before appending another Element, so that each Batch_File holds exactly one Element.
9. WHILE the filesystem Port calls for a Batch_File take at most 500 milliseconds in total and its uncompressed content is at most 1 MiB, THE Spool_Writer SHALL place each Element in the Ready_Area no later than 1 second after the later of: the moment the Batch_Age_Limit has elapsed since the Capture_Engine produced the Element's Record, and the moment the same Batch_Key's previous Batch finished its rename or failed.
10. THE Spool_Writer SHALL name and place the Batch_Files of each WebSocket connection, each SSE_Stream, and (where per-session Session batching is configured) each Session so that walking its Time_Buckets in ascending byte-wise path order, sorting file names byte-wise within each, and reading each file's Elements in list order lists its Records in ascending sequence number order.
11. THE MITM_Logger SHALL treat batching as enabled unless the configuration explicitly disables it.
12. IF a configured Batch_Record_Limit is not a whole number from 1 to 1,000,000, or a configured Batch_Age_Limit is not a whole number of seconds from 1 to 3,600, including where batching is disabled, THEN THE MITM_Logger SHALL log the invalid value and exit at startup with a non-zero status without accepting any connection.
13. WHEN the serialized size of an open Batch, before compression, reaches the Batch_Byte_Limit, THE Spool_Writer SHALL finalize the Batch, and SHALL NOT split, shorten, or reject an Element because that Element alone exceeds the Batch_Byte_Limit.
14. THE Spool_Writer SHALL write each Element to its Batch's file in the Tmp_Area when the Element is appended, and SHALL hold no Element of an open Batch in memory once it has been written there, so that an open Batch occupies the Tmp_Area and not memory.
15. IF a configured Batch_Byte_Limit is not a whole number of bytes of at least 1, a configured Inline_Payload_Limit is not a whole number of bytes of at least 0, or the configured Session batching mode is neither per-host nor per-session, THEN THE MITM_Logger SHALL log the invalid value and exit at startup with a non-zero status without accepting any connection.

### Requirement 5: YAML Batch_File format

**User Story:** As an ingest author, I want every spool file to be one YAML list of records that any YAML parser reads the same way, so that I can parse batches with standard tools and recover the exact captured bytes.

#### Acceptance Criteria

1. THE Spool_Writer SHALL write the uncompressed content of each Batch_File as one YAML 1.2 stream, encoded in UTF-8 without a byte order mark, that holds exactly one YAML document per Record in the order appended, each document beginning with a `---` line and having one Element mapping as its root node, with no directives, tags, anchors, aliases, or document end markers.
2. THE Spool_Writer SHALL write each Element as a YAML document whose root is a mapping containing a kind value, the Record_Identifier, the Capture_Time, and a schema version integer of at least 1, where the kind is one of twelve distinct fixed strings: HTTP exchange, WebSocket open, WebSocket message, WebSocket close, SSE open, SSE event, SSE close, Session open, Session settings, Session goaway, Session switch, and Session close.
3. THE Spool_Writer SHALL write every string value, including header names and values, URLs, identifiers, timestamps, error descriptions, and payloads, as a YAML double-quoted scalar.
4. THE Spool_Writer SHALL write each character of a double-quoted scalar in order, as an escape sequence when it is the double quote, the backslash, any of U+0000 to U+001F, any of U+007F to U+009F, U+2028, U+2029, U+FEFF, U+FFFE, or U+FFFF, and literally otherwise, using only the escapes `\"`, `\\`, `\0`, `\a`, `\b`, `\t`, `\n`, `\v`, `\f`, `\r`, `\e`, `\N`, `\L`, `\P`, `\x` with 2 hexadecimal digits, or `\u` with 4 hexadecimal digits.
5. THE Spool_Writer SHALL write every mapping key with a length of 1 to 64 characters, unique within its mapping, either as a double-quoted scalar or as a plain scalar of lowercase letters, digits, and underscores that begins with a lowercase letter and is not `y`, `n`, `yes`, `no`, `on`, `off`, `true`, `false`, or `null`, and SHALL write every non-string scalar only as a plain decimal integer from 0 to 9,007,199,254,740,991 with no sign or leading zero (except 0) or as the plain scalar `true` or `false`.
6. THE Spool_Writer SHALL write a payload larger than the Inline_Payload_Limit as a Payload_File under Requirement 8 and never as a scalar in a Batch_File, so that no scalar in a Batch_File holds more than the Inline_Payload_Limit of captured payload bytes.
7. FOR ALL Records, writing the Record as an Element and parsing the Batch_File with a YAML 1.2 core schema parser SHALL succeed and yield, as that Element's document, values that equal the Record's captured values after decoding each inline payload per its label and reading each Payload_File, with header values replaced only as Requirement 6 of the http-capture spec specifies (round-trip property).
8. Withdrawn: YAML 1.1 compatibility is not a goal. The Batch_File format is YAML 1.2, and the ingest side reads it with YAML 1.2 parsers. Criterion 3 still quotes every string value, so no scalar depends on implicit type resolution.
9. THE Spool_Writer SHALL write in every Element the same envelope keys, with the same names and meaning for every kind: the kind, the schema version, the Record_Identifier, the Capture_Time, the Session_Identifier, and the Normalized_Host; and in addition the Connection_Identifier and sequence number in every WS_Record and SSE_Record, the sequence number in every Session_Record, and the Exchange_Number wherever Requirement 4 criterion 4 of the http-capture spec requires it.
10. THE Spool_Writer SHALL write every timestamp in an Element in the 26-character form of Requirement 1 criterion 12.
11. THE Spool_Writer SHALL write every list of header fields, Trailers, and HTTP/2 settings as a YAML sequence in received order with one item per field holding its name and its value, and never as a mapping keyed by name, so that order, repeated fields, and name case survive.
12. THE Spool_Writer SHALL write every captured byte string that is not a payload (a header name or value, a request target, a reason phrase, a close reason, GOAWAY debug data) as a string when it is valid UTF-8, and otherwise in a form, defined by the schema, that marks it as base64 and decodes to exactly the captured bytes.
13. THE Spool_Writer SHALL express an absent value by omitting its key, SHALL write an empty sequence or an empty string only when the captured value was present and empty, and SHALL write no null value.
14. THE Spool_Writer SHALL write schema version 1 for the schema that design.md defines. A later change that removes a key or changes a key's type or meaning SHALL increase the schema version, and a change that only adds optional keys SHALL NOT.
15. THE design.md of this spec SHALL define the schema of every Element kind normatively (every key, its type, whether it is required, and its meaning) and give one complete reference Element per kind, and THE project SHALL keep those reference Elements in a Steering_Document for the spool format, so that later specs and Consumers share one definition.

### Requirement 6: Batch_File compression

**User Story:** As an operator, I want to optionally compress batch files with zstd, so that disk use stays low, especially with larger batches.

#### Acceptance Criteria

1. WHERE compression is enabled, THE Spool_Writer SHALL write each Batch_File as exactly one complete Zstandard frame (RFC 8878), not a skippable frame, with no dictionary, a window size of at most 8 MiB, and no bytes before or after the frame.
2. WHERE compression is enabled, THE Spool_Writer SHALL finish and close the complete frame in the Tmp_Area before issuing the rename, and SHALL name the file with the ".yaml.zst" extension.
3. WHERE compression is disabled, THE Spool_Writer SHALL write the uncompressed YAML document and name the file with the ".yaml" extension.
4. THE MITM_Logger SHALL treat compression as disabled unless the configuration explicitly enables it.
5. FOR ALL Batches, decompressing the compressed Batch_File with a conforming RFC 8878 decoder SHALL yield exactly the bytes of the uncompressed document for the same Batch (round-trip property).
6. IF compressing a Batch fails, THEN THE Spool_Writer SHALL handle it as a failed write under Requirement 2 criterion 4 and SHALL NOT write that Batch uncompressed or with the ".yaml" extension.

### Requirement 7: Atomic staging

**User Story:** As an ingest author, I want everything that reaches the ready area to have been staged, completed, and flushed first, and anything a dead process left half-staged to be discarded, so that a file's presence in the ready area is all I need to trust it.

#### Acceptance Criteria

1. THE MITM_Logger SHALL create every file that is destined for the Ready_Area as a Staging_File in the Tmp_Area, and SHALL create no file directly in the Ready_Area.
2. THE MITM_Logger SHALL move a Staging_File into the Ready_Area only after every byte of the file and all metadata that the file depends on is complete (for a Batch_File: every Element with its identifiers and sequence numbers, the finished Zstandard frame where compression is enabled, and every Payload_File that its Elements reference already moved under Requirement 8), the file is closed, and the file has been flushed under Requirement 10 criterion 5.
3. THE MITM_Logger SHALL include the run identifier of Requirement 1 criterion 16 in the name of every Staging_File, so that each Staging_File can be attributed to the process that created it.
4. THE MITM_Logger SHALL treat a Staging_File that another process created as invalid, SHALL never move, complete, append to, or read Records from it, and SHALL delete it at startup under Requirement 2 criterion 14.
5. IF deleting an abandoned Staging_File at startup fails, THEN THE MITM_Logger SHALL log the path and the cause, leave the file in the Tmp_Area, and continue starting.
6. THE MITM_Logger SHALL treat the Journal_Files of Requirement 9 as a hint only: a file's presence in the Ready_Area, and not a Journal_Line, is what makes it complete and valid, and THE MITM_Logger SHALL record nothing else in the Spool about a finalized file.
7. WHEN a Graceful_Shutdown completes, THE Tmp_Area SHALL contain no Staging_File that the exiting process created.

### Requirement 8: Payload files for large payloads

**User Story:** As an ingest author, I want large bodies stored complete as raw files beside the YAML, so that every byte is captured without multi-gigabyte YAML documents and an external process can find and remove unwanted large captures by file size.

#### Acceptance Criteria

1. WHEN a captured payload (an HTTP request or response body, a Data_Message, an SSE_Event, the trailing, undecoded, or request body bytes of a close SSE_Record, or a decoded field) is larger than the Inline_Payload_Limit, THE Spool_Writer SHALL store exactly its captured bytes, as Requirement 5 criterion 2 of the http-capture spec defines them, in one Payload_File with no encoding, escaping, framing, or compression, whatever the payload's size and whether or not Batch_File compression is enabled.
2. THE Spool_Writer SHALL create each Payload_File by moving the payload's Spill_File from the Tmp_Area into the Payload_Directory of the Record's Host_Directory with a same-filesystem no-replace rename and never by copying, creating the Payload_Directory with owner read, write, and execute permission only when it is missing.
3. THE Spool_Writer SHALL name each Payload_File as the Record_Identifier, an underscore, a payload tag of lowercase letters and digits that identifies the payload within its Record, and the extension ".bin", so that the name begins with the Record's Capture_Time.
4. WHEN a payload is stored as a Payload_File, THE Spool_Writer SHALL write in the Element, in place of the inline payload, the payload encoding label "file", the path of the Payload_File relative to the Spool path using "/" as the separator, and the length of the Payload_File in bytes.
5. THE Spool_Writer SHALL complete the rename of each Payload_File of a Record before writing that Record's Element to its Batch's file, so that a Batch_File in the Ready_Area never references a Payload_File that has not been moved.
6. IF moving a Payload_File fails, THEN THE MITM_Logger SHALL handle its Record as Requirement 5 criterion 7 of the http-capture spec specifies for a Spill_File failure, and SHALL delete any Payload_File already moved for that Record.
7. IF the write of a Batch fails under Requirement 2 criterion 4, THEN THE Spool_Writer SHALL delete from the Ready_Area the Payload_Files that the Batch's Elements reference, as an exception to Requirement 2 criterion 7's rule that only the Consumer removes files from the Ready_Area.
8. IF MITM_Logger terminates abruptly after moving a Payload_File and before appending the Journal_Line of the Batch_File that references it, THEN the Payload_File MAY remain in the Ready_Area until MITM_Logger next starts, when the collection of Requirement 9 criterion 13 removes it.
9. THE Spool_Writer SHALL NOT apply Time_Buckets or sealing to a Payload_Directory, SHALL create nothing in it but Payload_Files, and, once the Batch_File that references a Payload_File has been moved, SHALL perform no further operation on that Payload_File.
10. THE MITM_Logger SHALL impose no limit on the size or number of Payload_Files, and SHALL continue relaying, capturing, and writing when a Consumer or any other external process removes a Payload_File or a Batch_File from the Ready_Area at any time.

### Requirement 9: Finalize journal

**User Story:** As an ingest author, I want each proxy run to write its own tail-able, time-sortable journal files that list every batch file as it lands, so that my ingester can follow them, remember how far it has read, and decide for itself when to remove old journals and old captures.

#### Acceptance Criteria

1. WHEN MITM_Logger starts with a configured Spool path, THE Spool_Writer SHALL, before accepting any connection, create a new, empty Journal_File in the Journal_Directory with owner read and write permission only, without replacing an existing file, named as the 26-character timestamp of Requirement 1 criterion 12 for the time of creation, an underscore, the process id in decimal, and the extension ".log", and IF that fails, THEN THE MITM_Logger SHALL log the path and the cause and exit with a non-zero status.
2. IF the name of any file already in the Journal_Directory begins with a timestamp that is not earlier than the timestamp the Spool_Writer would use for a new Journal_File, THEN THE Spool_Writer SHALL use the latest such timestamp plus one nanosecond instead, so that sorting Journal_File names byte-wise lists them in the order they were created, including after the system clock moves backwards.
3. THE MITM_Logger SHALL append only to a Journal_File that the running process created, and SHALL never append to, truncate, rename, or delete any other file in the Journal_Directory, including a Journal_File of an earlier process whose final bytes are not a complete Journal_Line.
4. THE Spool_Writer SHALL perform every Journal_File creation and append from one task, which SHALL append the Journal_Lines in the order the renames completed, each with a single append of the complete line.
5. THE Spool_Writer SHALL append the Journal_Line of a Batch_File only after its rename into the Ready_Area and the flush of Requirement 10 criterion 6 have completed, and SHALL append no Journal_Line for a Batch whose write failed, so that every Journal_Line names a Batch_File that was complete in the Ready_Area when the line was appended.
6. THE Spool_Writer SHALL write only Journal_Lines to a Journal_File, and SHALL record nothing in the Journal_Directory about whether a Consumer has read, moved, or deleted a file.
7. WHERE built-in journal rotation is enabled, WHEN the current Journal_File holds at least one Journal_Line and has reached 64 MiB, or one hour has elapsed through the clock Port since it was created, THE Spool_Writer SHALL close the current Journal_File and then create a new Journal_File under criteria 1 and 2 before appending the next Journal_Line, and SHALL leave the earlier Journal_File in place, unchanged and under its own name.
8. THE MITM_Logger SHALL treat built-in journal rotation as enabled unless the configuration disables it, so that an external tool such as logrotate can take over rotation.
9. WHEN MITM_Logger receives SIGHUP, THE Spool_Writer SHALL close the current Journal_File and then create a new Journal_File under criteria 1 and 2 before appending the next Journal_Line, whether or not built-in rotation is enabled and whether or not an external tool has renamed, compressed, or removed the earlier file, and SHALL continue relaying, capturing, and writing Batch_Files meanwhile.
10. THE MITM_Logger SHALL treat the journal as a hint: it SHALL NOT flush a Journal_File to stable storage for each Journal_Line, and SHALL never delay a relayed connection, the capture of a Record, or the rename of a Batch_File because of the journal.
11. IF appending a Journal_Line fails, THEN THE Spool_Writer SHALL create a new Journal_File under criteria 1 and 2 and append the line there, and IF that also fails, THEN THE Spool_Writer SHALL log the path and the cause, delete from the Ready_Area the Batch_File and the Payload_Files listed in its Landing_Manifest, and handle the Batch as a failed write under Requirement 2 criterion 4, so that no file it moved stays in the Ready_Area without a Journal_Line.
12. THE Spool_Writer SHALL append the destination path of a Payload_File or a Batch_File to its Batch's Landing_Manifest before issuing the rename that moves the file into the Ready_Area, including before each retry to a different Time_Bucket, and SHALL delete the Landing_Manifest only after the Batch's Journal_Line has been appended or the files of a failed Batch have been removed.
13. WHEN MITM_Logger starts and holds the lock of Requirement 2 criterion 15, THE Spool_Writer SHALL, before accepting any connection, delete from the Ready_Area every file that a complete line of a Landing_Manifest in the Tmp_Area names and that has the name form of a Batch_File or a Payload_File, ignoring a named file that is absent, without listing any Ready_Area directory and without reading any Journal_File, so that a file a terminated process moved without appending its Journal_Line does not stay in the Ready_Area and the new process begins with an empty Tmp_Area.
14. IF MITM_Logger terminates abruptly while the host operating system keeps running, THEN each Journal_File SHALL contain only complete Journal_Lines, except that the newest MAY end with bytes that are not followed by an LF byte, which are not a Journal_Line and which a Consumer ignores.
15. IF the host loses power or the operating system crashes, THEN Journal_Lines and Landing_Manifests written shortly before the failure MAY be lost, a Batch_File MAY remain in the Ready_Area without a Journal_Line, and THE MITM_Logger SHALL NOT scan the Ready_Area at restart to find or remove such a file.
16. WHEN a Graceful_Shutdown completes, THE Spool_Writer SHALL have appended the Journal_Line of every Batch_File that the exiting process moved into the Ready_Area.
17. THE MITM_Logger SHALL impose no retention on Journal_Files, and SHALL continue writing when a Consumer or any other external process removes a Journal_File other than the current one; deciding when an old Journal_File or an old capture is no longer needed is the Consumer's responsibility.
18. Withdrawn: a closing line at the end of a closed Journal_File. The finality of a Journal_File is decided only by the newest-journal rule of criterion 19, which a Consumer can apply without reading the file and which needs no write at shutdown, rotation, or SIGHUP.
19. THE Spool_Writer SHALL append only to the newest Journal_File that it created, and SHALL create a new Journal_File only after it has closed the handle of the previous one, so that a Journal_File is final, and a Consumer or an external tool MAY read, compress, move, or delete it, exactly when the Journal_Directory holds a Journal_File with a later 26-character timestamp in its name. The existence of a newer Journal_File means that the Spool_Writer has handled the rotation or SIGHUP and closed the handle of the older file, and a rename of a Journal_File by an external tool is not that signal, because the Spool_Writer keeps its open handle, and keeps appending to the file under its new name, until it handles the SIGHUP. The newest Journal_File is never final, because a Consumer cannot tell an idle process from a stopped one, and it becomes final when a later process or a rotation creates a newer one.

### Requirement 10: Durability on abrupt termination and power loss

**User Story:** As an operator, I want an unexpected shutdown or a power loss to leave a clean spool whose ready area I can trust, so that a consumer never trips over corrupt or partial records.

#### Acceptance Criteria

1. IF the MITM_Logger process terminates abruptly while the host operating system keeps running, THEN every non-directory file in the Ready_Area SHALL be either a complete Payload_File or a complete Batch_File that, after zstd decompression when its name ends in ".yaml.zst", parses as one YAML stream per Requirement 5 with no missing or trailing bytes.
2. IF the process terminates abruptly while a Batch is open or before the rename of its file completed, THEN the partially written file SHALL exist only in the Tmp_Area, and no file named with that Batch_Identifier and no Element of that Batch SHALL exist in the Ready_Area.
3. IF the process terminates abruptly, THEN every Batch_File whose rename completed before termination SHALL remain in the Ready_Area byte for byte identical to its content at the rename, unless a Consumer removed it.
4. IF the process terminates abruptly while a WebSocket connection, SSE_Stream, or Session is open, THEN for every Record present with a sequence number n greater than 0, the Record of the same connection with sequence number n − 1 SHALL also be present in the same or an earlier Batch_File, unless a Consumer removed it or its Batch failed to write before termination.
5. WHEN all bytes of a Batch_File have been written in the Tmp_Area, THE Spool_Writer SHALL flush the file's contents to stable storage before issuing its rename, using a full-sync operation on platforms where a plain flush does not reach the storage device.
6. WHEN the rename of a Batch_File completes, THE Spool_Writer SHALL flush the Time_Bucket directory, every directory it created on that path, and the parent of the highest directory it created, to stable storage before issuing the rename of the next Batch_File of the same Batch_Key.
7. WHEN the Spool_Writer moves a Payload_File into a Payload_Directory, THE Spool_Writer SHALL flush the file's contents to stable storage before issuing its rename, as in criterion 5, and SHALL flush the Payload_Directory, and its parent when it created the Payload_Directory, before issuing the rename of the Batch_File that references the Payload_File.
8. IF the host loses power or the operating system crashes, THEN every Batch_File and every Payload_File present in the Ready_Area after restart SHALL be complete, and every Payload_File that a present Batch_File references SHALL be present, unless a Consumer or another external process removed it.
9. WHEN MITM_Logger starts after a power loss or crash, THE MITM_Logger SHALL perform no recovery beyond the collection of Requirement 9 criterion 13 and the Tmp_Area cleanup of Requirement 2 criterion 14 and SHALL NOT scan the Ready_Area.

### Requirement 11: Verification

**User Story:** As a maintainer, I want the spool's format and crash behavior checked automatically, so that a consumer can rely on every file it finds.

#### Acceptance Criteria

1. THE Workspace SHALL drive the Spool_Writer in this spec's tests with synthetic Records of every kind, constructed without opening a network socket.
2. THE Workspace SHALL include a test that parses every produced Batch_File with two independent YAML 1.2 parsers, and compares the decoded payloads to the bytes sent.
3. THE Workspace SHALL include crash tests that kill the process at points before and after each rename and verify the invariants of Requirement 10 criteria 1 to 4.
4. THE Workspace SHALL include a test that uses in-memory Port doubles to run the Domain_Core with no socket, file, or system clock access.
5. THE Workspace SHALL include a test that captures a payload many times larger than the Inline_Payload_Limit and checks that its Payload_File holds exactly the bytes sent and that its Element references it with the correct length.
6. THE Workspace SHALL include a test that starts MITM_Logger with Staging_Files of an earlier process in the Tmp_Area and checks that all are deleted and none reaches the Ready_Area.
7. THE Workspace SHALL include a test that kills the process between the rename of a Batch_File and the append of its Journal_Line, restarts it, and checks that the Batch_File and its Payload_Files are gone from the Ready_Area, that the earlier Journal_File is byte for byte unchanged, and that the new Journal_File has a name that sorts after it.
8. WHEN this spec is complete, THE Workspace SHALL have a passing CI run of every command in Requirement 1 criterion 10 of the foundation spec and of every test this spec adds.
9. THE Workspace SHALL include in-memory tests that check, for built-in rotation, SIGHUP, Graceful_Shutdown, injected append failures, and a kill at every Port call, that the writer creates a replacement Journal_File only after it has closed the handle of the file it replaces, that the writer appends nothing to any Journal_File except the newest one it created, that a Journal_File renamed by an external tool keeps receiving Journal_Lines until SIGHUP and is then closed with a newer Journal_File present, and that the finality rule of Requirement 9 criterion 19 never classifies a Journal_File as final while the writer can still append to it.
10. THE Workspace SHALL include a test that starts MITM_Logger with a Spool path, sends SIGHUP and then SIGTERM, and checks that the first Journal_File is unchanged after the second Journal_File exists, that the process exits with status 0, and that a Journal_File renamed by the test before the SIGHUP receives its later Journal_Lines until the SIGHUP, and a test that kills the process with SIGKILL and checks that the next run creates a Journal_File that sorts after the newest Journal_File of the killed run.
