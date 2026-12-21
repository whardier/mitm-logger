//! Property tests of the Spool layout: the Ready_Area paths.
//!
//! **Property 1: Ready_Area paths have the defined shape**
//!
//! **Validates: Requirements 1.3, 1.4, 1.5, 3.1, 8.9**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::path::PathBuf;
use std::time::Duration;

use mitm_ports::NormalizedHost;
use mitm_record::ids::SpoolTimestamp;
use mitm_record::record::RecordKind;
use mitm_spool::layout::{host_dir_name, host_dir_name_bytes, payload_dir_path, time_bucket_path};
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
