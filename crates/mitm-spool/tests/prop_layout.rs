//! Property tests of the Spool layout: the Ready_Area paths.
//!
//! **Property 1: Ready_Area paths have the defined shape**
//!
//! **Validates: Requirements 1.3, 1.4, 1.5, 3.1, 8.9**
//!
//! **Property 2: Host directory names are safe and injective**
//!
//! **Validates: Requirements 1.6, 1.7, 1.8, 1.9**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::path::PathBuf;
use std::time::Duration;

use mitm_ports::{NormalizedHost, is_plain_dns_name};
use mitm_record::ids::SpoolTimestamp;
use mitm_record::record::RecordKind;
use mitm_spool::layout::{
    LayoutError, MAX_NAME_LEN, host_dir_name, host_dir_name_bytes, payload_dir_path,
    time_bucket_path,
};
use proptest::prelude::*;

const CASES: u32 = 256;

/// The last whole second that a `SpoolTimestamp` accepts: 9999-12-31T23:59:59Z.
const MAX_SECS: u64 = 253_402_300_799;

/// The days from 1970-01-01 to a civil date, by Howard Hinnant's algorithm. It is written
/// here independently of the code under test.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(year: i64, month: i64) -> i64 {
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// A UTC calendar time that the Spool accepts, with the nanoseconds.
#[derive(Debug, Clone, Copy)]
struct Moment {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    nanos: u32,
}

impl Moment {
    fn timestamp(&self) -> SpoolTimestamp {
        let days = days_from_civil(self.year, self.month, self.day);
        let secs = days * 86_400 + self.hour * 3600 + self.minute * 60 + self.second;
        let secs = u64::try_from(secs).unwrap();
        assert!(secs <= MAX_SECS);
        SpoolTimestamp::from_duration(Duration::new(secs, self.nanos)).unwrap()
    }

    fn bucket(&self) -> String {
        format!(
            "{:04}{:02}{:02}/{:02}/{:02}",
            self.year, self.month, self.day, self.hour, self.minute
        )
    }
}

/// Calendar times over the whole range, with the edges of the range and of each field
/// over-represented.
fn moments() -> impl Strategy<Value = Moment> {
    let year = prop_oneof![
        Just(1970_i64),
        Just(1999),
        Just(2000),
        Just(9999),
        1970_i64..=9999
    ];
    let month = prop_oneof![Just(1_i64), Just(2), Just(12), 1_i64..=12];
    let hour = prop_oneof![Just(0_i64), Just(23), 0_i64..24];
    let minute = prop_oneof![Just(0_i64), Just(9), Just(59), 0_i64..60];
    let second = prop_oneof![Just(0_i64), Just(59), 0_i64..60];
    let nanos = prop_oneof![Just(0_u32), Just(999_999_999), 0_u32..1_000_000_000];
    (year, month, hour, minute, second, nanos, 0_i64..31).prop_map(
        |(year, month, hour, minute, second, nanos, day_pick)| {
            let last = days_in_month(year, month);
            let day = if day_pick >= 28 {
                last - (30 - day_pick).min(last - 1)
            } else {
                day_pick + 1
            };
            Moment {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nanos,
            }
        },
    )
}

fn kinds() -> impl Strategy<Value = RecordKind> {
    prop::sample::select(RecordKind::ALL.to_vec())
}

/// Hosts of at most 64 bytes, as arbitrary bytes, so the Host_Directory name always fits.
fn hosts() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..=64),
        "[a-z0-9-]{1,20}(\\.[a-z0-9-]{1,20}){0,2}".prop_map(String::into_bytes),
    ]
}

/// Hosts drawn from a tiny alphabet that holds the bytes of the escape syntax (`_`, hex
/// digits, `[`, `:`, `]`, `.`, `-`, uppercase, NUL, `/`, and a non-ASCII byte), so that two
/// different hosts often have the same escaped text unless the mapping is injective.
fn colliding_hosts() -> impl Strategy<Value = Vec<u8>> {
    let byte = prop::sample::select(vec![
        b'_', b'5', b'f', b'b', b'a', b'.', b'-', b'[', b']', b':', b'1', b'A', b'/', 0, 0xff,
    ]);
    prop::collection::vec(byte, 0..=6)
}

/// Hosts of arbitrary length, with the special shapes over-represented.
fn any_length_hosts() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..=400),
        prop::collection::vec(prop::sample::select(vec![b'a', b'.', b'-', b'0']), 0..=400),
        Just(Vec::new()),
        Just(b".".to_vec()),
        Just(b"..".to_vec()),
        Just(b"[::1]".to_vec()),
        Just(b"::1".to_vec()),
        Just(b"../..".to_vec()),
    ]
}

/// Whether a byte survives as itself in a Host_Directory name, written independently of the
/// code under test.
fn is_literal(byte: u8) -> bool {
    matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-')
}

/// The length that the design gives the name of `host`, computed independently.
fn expected_len(host: &[u8]) -> usize {
    if is_plain_dns_name(host) {
        host.len()
    } else {
        1 + host
            .iter()
            .map(|b| if is_literal(*b) { 1 } else { 3 })
            .sum::<usize>()
    }
}

/// Decodes an escaped name back to the host bytes, or `None` when it is not a valid escape.
fn decode_escaped(name: &str) -> Option<Vec<u8>> {
    let rest = name.strip_prefix('_')?.as_bytes();
    let mut host = Vec::new();
    let mut at = 0;
    while at < rest.len() {
        if rest[at] == b'_' {
            let hex = std::str::from_utf8(rest.get(at + 1..at + 3)?).ok()?;
            host.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            host.push(rest[at]);
            at += 1;
        }
    }
    Some(host)
}

/// The checks of Property 2 on the name of one host, whatever its length.
fn check_name(host: &[u8], name: &str) -> Result<(), TestCaseError> {
    prop_assert!(!name.is_empty());
    prop_assert!(name.len() <= MAX_NAME_LEN);
    prop_assert!(
        name.bytes().all(|b| b.is_ascii_lowercase()
            || b.is_ascii_digit()
            || matches!(b, b'.' | b'_' | b'-')),
        "name {name:?} leaves the alphabet"
    );
    prop_assert!(name != "." && name != "..");
    prop_assert!(!name.contains('/'));
    prop_assert_eq!(name.len(), expected_len(host));
    if is_plain_dns_name(host) {
        prop_assert_eq!(name.as_bytes(), host);
    } else {
        prop_assert!(name.starts_with('_'));
        let decoded = decode_escaped(name);
        prop_assert_eq!(decoded.as_deref(), Some(host));
    }
    Ok(())
}

/// The directory name that the design assigns to each Record kind.
fn expected_kind_dir(kind: RecordKind) -> &'static str {
    match kind {
        RecordKind::HttpExchange => "http",
        RecordKind::WsOpen | RecordKind::WsMessage | RecordKind::WsClose => "ws",
        RecordKind::SseOpen | RecordKind::SseEvent | RecordKind::SseClose => "sse",
        RecordKind::SessionOpen
        | RecordKind::SessionSettings
        | RecordKind::SessionGoaway
        | RecordKind::SessionSwitch
        | RecordKind::SessionClose => "session",
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Property 1: the Time_Bucket path is `ready/<host-dir>/<kind>/<YYYYMMDD>/<HH>/<MM>`.
    #[test]
    fn time_bucket_path_has_the_defined_shape(
        host in hosts(),
        kind in kinds(),
        moment in moments(),
    ) {
        let host_dir = host_dir_name_bytes(&host).unwrap();
        let path = time_bucket_path(&host_dir, kind, moment.timestamp());
        let expected = format!(
            "ready/{host_dir}/{}/{}",
            expected_kind_dir(kind),
            moment.bucket()
        );
        prop_assert_eq!(path, PathBuf::from(expected));
    }

    /// Property 1: the Payload_Directory is `ready/<host-dir>/payload`.
    #[test]
    fn payload_directory_has_the_defined_shape(host in hosts()) {
        let host_dir = host_dir_name_bytes(&host).unwrap();
        prop_assert_eq!(
            payload_dir_path(&host_dir),
            PathBuf::from(format!("ready/{host_dir}/payload"))
        );
    }

    /// Property 2: two different hosts never share a Host_Directory name.
    #[test]
    fn different_hosts_have_different_names(
        (a, b) in prop_oneof![
            (colliding_hosts(), colliding_hosts()),
            (hosts(), hosts()),
            // A host and a near copy of it, so that equal prefixes are common.
            hosts().prop_flat_map(|a| {
                let mut longer = a.clone();
                longer.push(b'_');
                (Just(a.clone()), prop_oneof![Just(longer), Just(a.iter().rev().copied().collect())])
            }),
        ],
    ) {
        let name_a = host_dir_name_bytes(&a).unwrap();
        let name_b = host_dir_name_bytes(&b).unwrap();
        if a == b {
            prop_assert_eq!(name_a, name_b);
        } else {
            prop_assert_ne!(name_a, name_b);
        }
    }

    /// Property 2: every name is safe, and a host of at most 64 bytes always has one.
    #[test]
    fn names_are_safe_for_short_hosts(
        host in prop_oneof![
            hosts(),
            colliding_hosts(),
            any_length_hosts().prop_map(|mut h| { h.truncate(64); h }),
        ],
    ) {
        let name = host_dir_name_bytes(&host).unwrap();
        check_name(&host, &name)?;
        prop_assert!(name.len() <= 193);
    }

    /// Property 2: a host of any length either has a safe name or fails as too long, exactly
    /// when its name would exceed 255 bytes.
    #[test]
    fn long_hosts_fail_exactly_when_the_name_is_too_long(host in any_length_hosts()) {
        let expected = expected_len(&host);
        match host_dir_name_bytes(&host) {
            Ok(name) => {
                prop_assert!(expected <= MAX_NAME_LEN);
                check_name(&host, &name)?;
            }
            Err(LayoutError::HostDirNameTooLong { len }) => {
                prop_assert!(expected > MAX_NAME_LEN);
                prop_assert_eq!(len, expected);
            }
        }
    }

    /// Property 1: the Host_Directory does not depend on the port of a URL.
    #[test]
    fn host_directory_ignores_the_port(
        base in prop_oneof![
            "[a-z0-9-]{1,20}(\\.[a-z0-9-]{1,20}){0,2}",
            Just("[2001:db8::1]".to_string()),
            Just("[::1]".to_string()),
        ],
        port in 1_u16..=u16::MAX,
        other_port in 1_u16..=u16::MAX,
    ) {
        let bare = host_dir_name(&NormalizedHost::new(base.as_bytes())).unwrap();
        let with_port = host_dir_name(&NormalizedHost::new(
            format!("{base}:{port}").as_bytes(),
        ))
        .unwrap();
        let with_other = host_dir_name(&NormalizedHost::new(
            format!("{base}:{other_port}").as_bytes(),
        ))
        .unwrap();
        prop_assert_eq!(&bare, &with_port);
        prop_assert_eq!(&bare, &with_other);
    }
}

/// Fixed times: the epoch, a leap day, and the last second that the Spool accepts.
#[test]
fn time_bucket_path_examples() {
    let at = |secs: u64| SpoolTimestamp::from_duration(Duration::from_secs(secs)).unwrap();
    assert_eq!(
        time_bucket_path("h", RecordKind::HttpExchange, at(0)),
        PathBuf::from("ready/h/http/19700101/00/00")
    );
    // 2024-02-29T01:02:03Z
    assert_eq!(
        time_bucket_path("h", RecordKind::SseEvent, at(1_709_168_523)),
        PathBuf::from("ready/h/sse/20240229/01/02")
    );
    assert_eq!(
        time_bucket_path("h", RecordKind::SessionClose, at(MAX_SECS)),
        PathBuf::from("ready/h/session/99991231/23/59")
    );
}

/// Property 2 fixed cases: the hosts that the design names.
#[test]
fn host_directory_name_examples() {
    let name = |host: &[u8]| host_dir_name_bytes(host).unwrap();
    assert_eq!(name(b"[::1]"), "__5b_3a_3a1_5d");
    assert_eq!(name(b"[2001:db8::1]"), "__5b2001_3adb8_3a_3a1_5d");
    assert_eq!(name(b"::1"), "__3a_3a1");
    assert_eq!(name(b""), "_");
    assert_eq!(name(b"."), "_.");
    assert_eq!(name(b".."), "_..");
    assert_eq!(name(b"a_b"), "_a_5fb");
    assert_eq!(name(b"example.com"), "example.com");
    assert_eq!(name(b"a%b"), "_a_25b");
    assert_eq!(name(&[0xff, 0x00, b'/']), "__ff_00_2f");
    assert_ne!(name(b"[::1]"), name(b"::1"));
}

/// Property 2 fixed case: a 300-byte host is too long, so no directory is created.
#[test]
fn a_300_byte_host_has_no_directory_name() {
    for host in [vec![b'a'; 300], vec![0xff_u8; 300]] {
        assert!(matches!(
            host_dir_name_bytes(&host),
            Err(LayoutError::HostDirNameTooLong { .. })
        ));
    }
    // The longest Plain_DNS_Name is used as is.
    let longest = format!(
        "{}.{}.{}.{}",
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(61)
    );
    assert_eq!(longest.len(), 253);
    assert_eq!(host_dir_name_bytes(longest.as_bytes()).unwrap(), longest);
}
