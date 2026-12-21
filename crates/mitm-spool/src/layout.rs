//! layout: the names and paths of the Spool.
//!
//! This module holds the Host_Directory encoding, the Time_Bucket and Payload_File paths, the
//! Batch_Identifier forms, the Batch_File and Staging_File names, and the matchers that accept
//! only names the Spool_Writer itself produces (Requirement 1). Every path returned here is
//! relative to the Spool path and uses `/`-free components, so a caller joins it to the Spool
//! path through the filesystem Port.

use std::fmt;
use std::path::PathBuf;

use mitm_ports::{NormalizedHost, is_plain_dns_name};
use mitm_record::ids::{GeneratedId, IdGenerator, RunId, SpoolTimestamp, render_sequence};
use mitm_record::payload::PayloadTag;
use mitm_record::record::{BatchKey, RecordKind};

/// The longest name, in bytes, that the Spool_Writer creates (Requirement 1 criteria 8 and 10).
pub const MAX_NAME_LEN: usize = 255;

/// The name of the Tmp_Area directory.
pub const TMP_DIR: &str = "tmp";
/// The name of the Ready_Area root directory.
pub const READY_DIR: &str = "ready";
/// The name of the Journal_Directory.
pub const JOURNAL_DIR: &str = "journal";
/// The name of the advisory lock file.
pub const LOCK_FILE: &str = "lock";
/// The name of the Payload_Directory inside a Host_Directory.
pub const PAYLOAD_DIR: &str = "payload";

/// The extension of an uncompressed Batch_File.
pub const YAML_EXTENSION: &str = ".yaml";
/// The extension of a zstd-compressed Batch_File.
pub const YAML_ZSTD_EXTENSION: &str = ".yaml.zst";
/// The extension of a Payload_File.
pub const PAYLOAD_EXTENSION: &str = ".bin";
/// The extension of a Staging_File.
pub const STAGING_EXTENSION: &str = ".tmp";

/// Why a name could not be formed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutError {
    /// The encoded Host_Directory name exceeds 255 bytes (Requirement 1 criterion 9).
    HostDirNameTooLong {
        /// The length the encoded name would have.
        len: usize,
    },
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LayoutError::HostDirNameTooLong { len } => {
                write!(f, "host directory name too long ({len} bytes)")
            }
        }
    }
}

impl std::error::Error for LayoutError {}

/// Returns true for a byte that a Host_Directory name keeps as itself.
fn is_host_dir_literal(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.' || byte == b'-'
}

/// Returns the lowercase hex digit for a value below 16.
fn hex_digit(value: u8) -> char {
    char::from(if value < 10 {
        b'0'.saturating_add(value)
    } else {
        b'a'.saturating_add(value.saturating_sub(10))
    })
}

/// Forms the Host_Directory name of a host held as raw bytes (Requirement 1 criteria 6 to 9).
///
/// A Plain_DNS_Name is used as is. Any other host becomes `_` followed by the host with every
/// byte outside `[a-z0-9.-]` written as `_` and two lowercase hex digits, which is injective
/// because every `_` of the escaped form starts a 3-byte escape and a Plain_DNS_Name never
/// contains `_`.
pub fn host_dir_name_bytes(host: &[u8]) -> Result<String, LayoutError> {
    let name = if is_plain_dns_name(host) {
        host.iter()
            .map(|byte| char::from(*byte))
            .collect::<String>()
    } else {
        let mut name = String::with_capacity(host.len().saturating_add(1));
        name.push('_');
        for byte in host {
            if is_host_dir_literal(*byte) {
                name.push(char::from(*byte));
            } else {
                name.push('_');
                name.push(hex_digit(byte >> 4));
                name.push(hex_digit(byte & 0x0f));
            }
        }
        name
    };
    if name.len() > MAX_NAME_LEN {
        return Err(LayoutError::HostDirNameTooLong { len: name.len() });
    }
    Ok(name)
}

/// Forms the Host_Directory name of a Normalized_Host.
pub fn host_dir_name(host: &NormalizedHost) -> Result<String, LayoutError> {
    host_dir_name_bytes(host.as_bytes())
}

/// Returns the three Time_Bucket path components `YYYYMMDD`, `HH`, and `MM` of a timestamp.
pub fn bucket_components(time: SpoolTimestamp) -> [String; 3] {
    let civil = time.civil();
    [
        format!("{:04}{:02}{:02}", civil.year, civil.month, civil.day),
        format!("{:02}", civil.hour),
        format!("{:02}", civil.minute),
    ]
}

/// Returns the path of a Host_Directory relative to the Spool path.
pub fn host_dir_path(host_dir: &str) -> PathBuf {
    [READY_DIR, host_dir].iter().collect()
}

/// Returns the path of a Time_Bucket relative to the Spool path (Requirement 1 criteria 3 and 4).
pub fn time_bucket_path(host_dir: &str, kind: RecordKind, time: SpoolTimestamp) -> PathBuf {
    let [day, hour, minute] = bucket_components(time);
    let mut path = host_dir_path(host_dir);
    path.push(kind.directory());
    path.push(day);
    path.push(hour);
    path.push(minute);
    path
}

/// Returns the path of a Payload_Directory relative to the Spool path (Requirement 8 criterion 9).
pub fn payload_dir_path(host_dir: &str) -> PathBuf {
    let mut path = host_dir_path(host_dir);
    path.push(PAYLOAD_DIR);
    path
}

/// Returns the name of a Payload_File: `<Record_Identifier>_<tag>.bin` (Requirement 8 criterion 3).
pub fn payload_file_name(record_identifier: &str, tag: PayloadTag) -> String {
    format!("{record_identifier}_{}{PAYLOAD_EXTENSION}", tag.as_str())
}

/// Returns the path of a Payload_File relative to the Spool path.
pub fn payload_file_path(host_dir: &str, record_identifier: &str, tag: PayloadTag) -> PathBuf {
    let mut path = payload_dir_path(host_dir);
    path.push(payload_file_name(record_identifier, tag));
    path
}

/// Forms the Batch_Identifier of a Batch (Requirement 1 criteria 13 and 15).
///
/// A per-host Batch (HTTP, or Session with per-host batching) is `T_G` with G a new generated
/// id taken from `ids`. A WebSocket, SSE, or per-session Batch is `T_G_S` with G the
/// Connection_Identifier or Session_Identifier of the key and S the sequence number of the
/// Batch's first Element. `open` is the Batch_Open_Time.
pub fn batch_identifier(
    open: SpoolTimestamp,
    key: &BatchKey,
    first_sequence: u64,
    ids: &IdGenerator,
) -> String {
    let time = open.render();
    match key {
        BatchKey::Http(_) | BatchKey::SessionHost(_) => format!("{time}_{}", ids.next()),
        BatchKey::Session(id) | BatchKey::Ws(id) | BatchKey::Sse(id) => {
            format!("{time}_{id}_{}", render_sequence(first_sequence))
        }
    }
}

/// Returns the Batch_File name: the Batch_Identifier plus the run's extension (Requirement 1
/// criterion 10).
pub fn batch_file_name(batch_identifier: &str, compressed: bool) -> String {
    let extension = if compressed {
        YAML_ZSTD_EXTENSION
    } else {
        YAML_EXTENSION
    };
    format!("{batch_identifier}{extension}")
}

/// The kinds of Staging_File with a per-file counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagingKind {
    /// An in-progress Batch_File.
    Batch,
    /// A Spill_File.
    Spill,
    /// A Landing_Manifest.
    Manifest,
}

impl StagingKind {
    /// Returns the file name prefix.
    pub fn prefix(&self) -> &'static str {
        match self {
            StagingKind::Batch => "batch",
            StagingKind::Spill => "spill",
            StagingKind::Manifest => "manifest",
        }
    }
}

/// Forms a Staging_File name `<prefix>_<run>_<counter>.tmp` from a generated id.
pub fn staging_name(kind: StagingKind, id: GeneratedId) -> String {
    format!(
        "{}_{}_{:016x}{STAGING_EXTENSION}",
        kind.prefix(),
        id.run(),
        id.counter()
    )
}

/// Forms the name of the startup check file, `check_<run>.tmp`.
pub fn check_name(run: RunId) -> String {
    format!("check_{run}{STAGING_EXTENSION}")
}

/// Returns true when `text` is exactly `len` lowercase hexadecimal digits.
fn is_lower_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Returns true when `name` matches
/// `^(batch|spill|manifest)_[0-9a-f]{32}_[0-9a-f]{16}\.tmp$` or `^check_[0-9a-f]{32}\.tmp$`
/// (Requirement 2 criterion 14).
pub fn is_staging_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(STAGING_EXTENSION) else {
        return false;
    };
    let mut parts = stem.split('_');
    let (Some(prefix), Some(run)) = (parts.next(), parts.next()) else {
        return false;
    };
    if !is_lower_hex(run, 32) {
        return false;
    }
    match (prefix, parts.next(), parts.next()) {
        ("check", None, None) => true,
        ("batch" | "spill" | "manifest", Some(counter), None) => is_lower_hex(counter, 16),
        _ => false,
    }
}

/// Returns true for a non-empty name of at most 255 bytes drawn from `[0-9A-Za-z._-]`.
fn is_identifier_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Returns true for a Host_Directory name: `[a-z0-9._-]`, 1 to 255 bytes, not `.` or `..`.
fn is_host_dir_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name != "."
        && name != ".."
        && name.bytes().all(|b| is_host_dir_literal(b) || b == b'_')
}

/// Returns true when `text` is exactly `len` ASCII digits whose value is below `limit`.
fn is_digits_below(text: &str, len: usize, limit: u32) -> bool {
    text.len() == len
        && text.bytes().all(|b| b.is_ascii_digit())
        && text.parse::<u32>().is_ok_and(|value| value < limit)
}

/// A path under the Ready_Area that `parse_ready_path` accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadyPath {
    /// A Batch_File in a Time_Bucket.
    Batch,
    /// A Payload_File in a Payload_Directory.
    Payload,
}

/// Accepts a path relative to the Spool path, with `/` as the separator, only when it names a
/// Batch_File or a Payload_File in the shape this module produces: every component in its
/// grammar, no empty component, no `.` or `..`, and no leading `/` (Requirement 9 criterion 13).
pub fn parse_ready_path(path: &str) -> Option<ReadyPath> {
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        [ready, host, kind, day, hour, minute, file] => {
            let kind_ok = RecordKind::ALL.iter().any(|k| k.directory() == *kind);
            let file_ok = is_identifier_name(file)
                && (file.ends_with(YAML_ZSTD_EXTENSION) || file.ends_with(YAML_EXTENSION));
            (*ready == READY_DIR
                && is_host_dir_name(host)
                && kind_ok
                && is_digits_below(day, 8, u32::MAX)
                && is_digits_below(hour, 2, 24)
                && is_digits_below(minute, 2, 60)
                && file_ok)
                .then_some(ReadyPath::Batch)
        }
        [ready, host, payload, file] => (*ready == READY_DIR
            && is_host_dir_name(host)
            && *payload == PAYLOAD_DIR
            && is_identifier_name(file)
            && file.ends_with(PAYLOAD_EXTENSION))
        .then_some(ReadyPath::Payload),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn time(secs: u64, nanos: u32) -> SpoolTimestamp {
        SpoolTimestamp::from_duration(Duration::new(secs, nanos)).unwrap()
    }

    fn name(host: &[u8]) -> String {
        host_dir_name_bytes(host).unwrap()
    }

    #[test]
    fn plain_dns_names_are_used_as_is() {
        assert_eq!(name(b"example.com"), "example.com");
        assert_eq!(name(b"127.0.0.1"), "127.0.0.1");
        assert_eq!(name(b"a-b.c"), "a-b.c");
    }

    #[test]
    fn other_hosts_are_escaped() {
        assert_eq!(name(b"[::1]"), "__5b_3a_3a1_5d");
        assert_eq!(name(b"[2001:db8::1]"), "__5b2001_3adb8_3a_3a1_5d");
        assert_eq!(name(b"::1"), "__3a_3a1");
        assert_eq!(name(b""), "_");
        assert_eq!(name(b"a_b"), "_a_5fb");
        assert_eq!(name(b"a/../b"), "_a_2f.._2fb");
        assert_eq!(name(&[0xff, 0x00]), "__ff_00");
        assert_eq!(name(b".."), "_..");
    }

    #[test]
    fn overlong_names_are_refused() {
        assert_eq!(
            host_dir_name_bytes(&[0xff; 300]),
            Err(LayoutError::HostDirNameTooLong { len: 901 })
        );
        assert_eq!(name(&[0xff; 64]).len(), 193);
    }

    #[test]
    fn host_dir_name_uses_the_host_bytes() {
        let host = NormalizedHost::from_normalized(b"Example.com".to_vec());
        assert_eq!(host_dir_name(&host).unwrap(), "__45xample.com");
    }

    #[test]
    fn time_bucket_path_is_zero_padded_utc() {
        // 2023-11-14T22:13:20Z
        let path = time_bucket_path("example.com", RecordKind::WsMessage, time(1_700_000_000, 5));
        assert_eq!(path, PathBuf::from("ready/example.com/ws/20231114/22/13"));
        let early = time_bucket_path("h", RecordKind::HttpExchange, time(0, 0));
        assert_eq!(early, PathBuf::from("ready/h/http/19700101/00/00"));
        assert_eq!(payload_dir_path("h"), PathBuf::from("ready/h/payload"));
    }

    #[test]
    fn payload_file_names_follow_the_record_identifier() {
        assert_eq!(
            payload_file_path("h", "T_G", PayloadTag::Res),
            PathBuf::from("ready/h/payload/T_G_res.bin")
        );
    }

    #[test]
    fn batch_identifiers_have_the_defined_forms() {
        let ids = IdGenerator::new(RunId::from_u128(1));
        let open = time(1_700_000_000, 5);
        let host = NormalizedHost::from_normalized(b"h".to_vec());
        let stamp = open.render();

        let http = batch_identifier(open, &BatchKey::Http(host.clone()), 0, &ids);
        let parts: Vec<&str> = http.split('_').collect();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts.first().copied(), Some(stamp.as_str()));
        assert_eq!(parts.get(1).map(|p| p.len()), Some(49));

        let conn = ids.next();
        let ws = batch_identifier(open, &BatchKey::Ws(conn), 7, &ids);
        assert_eq!(ws, format!("{stamp}_{conn}_00000000000000000007"));
        let session = batch_identifier(open, &BatchKey::Session(conn), 0, &ids);
        assert_eq!(session, format!("{stamp}_{conn}_00000000000000000000"));

        assert_eq!(batch_file_name("x", false), "x.yaml");
        assert_eq!(batch_file_name("x", true), "x.yaml.zst");
    }

    #[test]
    fn staging_names_match_the_grammar() {
        let ids = IdGenerator::new(RunId::from_u128(0xabc));
        let id = ids.next();
        for kind in [
            StagingKind::Batch,
            StagingKind::Spill,
            StagingKind::Manifest,
        ] {
            let staged = staging_name(kind, id);
            assert!(is_staging_name(&staged), "{staged}");
        }
        assert!(is_staging_name(&check_name(ids.run())));
        for bad in [
            "",
            "batch.tmp",
            "batch_x_y.tmp",
            "check_00000000000000000000000000000abc_0000000000000000.tmp",
            "batch_00000000000000000000000000000ABC_0000000000000000.tmp",
            "batch_00000000000000000000000000000abc_0000000000000000.yaml",
            "other_00000000000000000000000000000abc_0000000000000000.tmp",
            "batch_00000000000000000000000000000abc_0000000000000000_x.tmp",
        ] {
            assert!(!is_staging_name(bad), "{bad}");
        }
    }

    #[test]
    fn ready_paths_are_parsed_strictly() {
        let batch = "ready/example.com/http/20231114/22/13/T_G.yaml";
        assert_eq!(parse_ready_path(batch), Some(ReadyPath::Batch));
        let zst = "ready/__5b_3a_3a1_5d/session/20231114/22/13/T_G_S.yaml.zst";
        assert_eq!(parse_ready_path(zst), Some(ReadyPath::Batch));
        assert_eq!(
            parse_ready_path("ready/example.com/payload/T_G_req.bin"),
            Some(ReadyPath::Payload)
        );
        for bad in [
            "",
            "/ready/h/payload/a.bin",
            "ready/h/payload/../a.bin",
            "ready/../payload/a.bin",
            "ready/h/payload/a.txt",
            "ready/h/other/20231114/22/13/a.yaml",
            "ready/h/http/20231114/24/13/a.yaml",
            "ready/h/http/20231114/22/60/a.yaml",
            "ready/h/http/2023111/22/13/a.yaml",
            "ready/h/http/20231114/22/13/a.txt",
            "ready/h/http/20231114/22/13/",
            "ready/H/http/20231114/22/13/a.yaml",
            "tmp/h/payload/a.bin",
            "ready/h/http/20231114/22/13/a.yaml/",
            "ready//payload/a.bin",
            "ready/h/payload/a.bin\n",
        ] {
            assert_eq!(parse_ready_path(bad), None, "{bad:?}");
        }
    }
}
