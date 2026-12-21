//! Property tests for `SpoolTimestamp`.
//!
//! Feature: mitm-logger-spool, Property 3 (timestamp part): Identifiers render to their defined
//! components. The oracle finds the date by counting years and months from 1970, which shares no
//! code or algorithm with the crate's civil-date conversion.
//!
//! **Validates: Requirements 1.12, 1.16, 1.17**

use std::time::{Duration, UNIX_EPOCH};

use mitm_record::ids::{SpoolTimestamp, TIMESTAMP_LEN, TimestampError};
use proptest::prelude::*;

const CASES: u32 = 256;
/// 9999-12-31T23:59:59Z in seconds since the epoch.
const MAX_SECS: u64 = 253_402_300_799;
const SECS_PER_DAY: u64 = 86_400;

fn is_leap(year: u64) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn month_len(year: u64, month: u64) -> u64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if is_leap(year) => 29,
        _ => 28,
    }
}

/// Renders by walking whole years, then whole months, then days.
fn oracle(secs: u64, nanos: u32) -> String {
    let mut days = secs / SECS_PER_DAY;
    let rem = secs % SECS_PER_DAY;
    let mut year = 1970;
    loop {
        let len = if is_leap(year) { 366 } else { 365 };
        if days < len {
            break;
        }
        days -= len;
        year += 1;
    }
    let mut month = 1;
    while days >= month_len(year, month) {
        days -= month_len(year, month);
        month += 1;
    }
    let day = days + 1;
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}.{nanos:09}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Seconds anywhere in range, with extra weight near both ends and on day boundaries.
fn in_range_secs() -> impl Strategy<Value = u64> {
    prop_oneof![
        4 => 0..=MAX_SECS,
        1 => 0..=100_000u64,
        1 => (MAX_SECS - 100_000)..=MAX_SECS,
        // Day starts and day ends, which land on every month, year, and leap-day boundary.
        2 => (0..=MAX_SECS / SECS_PER_DAY, prop::bool::ANY).prop_map(|(day, end)| {
            day * SECS_PER_DAY + if end { SECS_PER_DAY - 1 } else { 0 }
        }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    #[test]
    fn render_matches_the_counting_oracle_and_parse_inverts_it(
        secs in in_range_secs(),
        nanos in 0u32..1_000_000_000,
    ) {
        let time = UNIX_EPOCH + Duration::new(secs, nanos);
        let timestamp = SpoolTimestamp::from_system_time(time).unwrap();
        let rendered = timestamp.render();
        prop_assert_eq!(rendered.len(), TIMESTAMP_LEN);
        prop_assert_eq!(&rendered, &oracle(secs, nanos));
        prop_assert_eq!(SpoolTimestamp::parse(&rendered), Ok(timestamp));
        prop_assert_eq!(timestamp.unix_secs(), secs);
        prop_assert_eq!(timestamp.subsec_nanos(), nanos);
    }

    #[test]
    fn times_after_year_9999_are_rejected(
        extra in 1u64..=1_000_000_000_000,
        nanos in 0u32..1_000_000_000,
    ) {
        let time = UNIX_EPOCH + Duration::new(MAX_SECS + extra, nanos);
        prop_assert_eq!(
            SpoolTimestamp::from_system_time(time),
            Err(TimestampError::AfterYear9999)
        );
    }

    #[test]
    fn times_before_1970_are_rejected(
        before in 1u64..=1_000_000_000_000,
        nanos in 0u32..1_000_000_000,
    ) {
        let time = UNIX_EPOCH - Duration::new(before, nanos);
        prop_assert_eq!(
            SpoolTimestamp::from_system_time(time),
            Err(TimestampError::BeforeEpoch)
        );
    }
}

#[test]
fn range_ends_render_as_defined() {
    let first = SpoolTimestamp::from_system_time(UNIX_EPOCH).unwrap();
    assert_eq!(first.render(), "19700101T000000.000000000Z");
    let last = SpoolTimestamp::from_duration(Duration::new(MAX_SECS, 999_999_999)).unwrap();
    assert_eq!(last.render(), "99991231T235959.999999999Z");
    assert!(SpoolTimestamp::from_duration(Duration::new(MAX_SECS + 1, 0)).is_err());
}
