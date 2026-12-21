//! Identifier types and generators: the run identifier, generated identifiers, and the
//! 26-character UTC timestamp that begins every Record_Identifier and Batch_Identifier
//! (Requirement 1 criteria 11, 12, 16, and 17 of the spool spec).
//!
//! The date conversion is pure integer arithmetic, so the crate needs no date-time dependency.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The number of seconds in one day.
const SECS_PER_DAY: u64 = 86_400;
/// Days from 0000-03-01 to 1970-01-01, the shift of the civil-date algorithm.
const DAYS_TO_UNIX_EPOCH: u64 = 719_468;
/// Days in one 400-year era of the proleptic Gregorian calendar.
const DAYS_PER_ERA: u64 = 146_097;
/// The largest valid second count: 9999-12-31T23:59:59Z.
const MAX_SECS: u64 = 253_402_300_799;
/// Nanoseconds in one second.
const NANOS_PER_SEC: u32 = 1_000_000_000;
/// The length of the rendered timestamp, `YYYYMMDDTHHMMSS.NNNNNNNNNZ`.
pub const TIMESTAMP_LEN: usize = 26;

/// The 128-bit random identifier drawn once per process start, rendered as 32 lowercase
/// hexadecimal digits. The binary draws the value; the Domain_Core never reads process state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RunId(u128);

impl RunId {
    /// Builds a run identifier from 128 bits.
    pub fn from_u128(value: u128) -> Self {
        RunId(value)
    }

    /// Builds a run identifier from 16 bytes, most significant byte first.
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        RunId(u128::from_be_bytes(bytes))
    }

    /// Returns the 128 bits of the identifier.
    pub fn as_u128(&self) -> u128 {
        self.0
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

/// An identifier unique across runs, rendered as `<32 hex>-<16 hex>`: the run identifier, a
/// hyphen, and the per-run counter, in lowercase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GeneratedId {
    run: RunId,
    counter: u64,
}

impl GeneratedId {
    /// Returns the run identifier part.
    pub fn run(&self) -> RunId {
        self.run
    }

    /// Returns the counter part.
    pub fn counter(&self) -> u64 {
        self.counter
    }
}

impl fmt::Display for GeneratedId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{:016x}", self.run, self.counter)
    }
}

/// Hands out the generated identifiers of one run. The counter starts at 0 and is atomic, so
/// one generator shared between tasks never repeats an identifier within the run.
#[derive(Debug)]
pub struct IdGenerator {
    run: RunId,
    next: AtomicU64,
}

impl IdGenerator {
    /// Creates a generator for `run` whose first identifier has counter 0.
    pub fn new(run: RunId) -> Self {
        IdGenerator {
            run,
            next: AtomicU64::new(0),
        }
    }

    /// Returns the run identifier of this generator.
    pub fn run(&self) -> RunId {
        self.run
    }

    /// Returns the next identifier. The counter is 64 bits, so it does not wrap in practice.
    pub fn next(&self) -> GeneratedId {
        GeneratedId {
            run: self.run,
            counter: self.next.fetch_add(1, Ordering::Relaxed),
        }
    }
}

/// Renders a sequence number as 20 zero-padded decimal digits (Requirement 1 criteria 14 and 15).
pub fn render_sequence(sequence: u64) -> String {
    format!("{sequence:020}")
}

/// Why a time or a string is not a valid timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampError {
    /// The time is before 1970-01-01T00:00:00Z.
    BeforeEpoch,
    /// The time is after 9999-12-31T23:59:59.999999999Z.
    AfterYear9999,
    /// The text is not the 26-character form `YYYYMMDDTHHMMSS.NNNNNNNNNZ` of a valid time.
    Malformed,
}

impl fmt::Display for TimestampError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TimestampError::BeforeEpoch => write!(f, "time is before 1970-01-01T00:00:00Z"),
            TimestampError::AfterYear9999 => {
                write!(f, "time is after 9999-12-31T23:59:59.999999999Z")
            }
            TimestampError::Malformed => {
                write!(f, "not a timestamp of the form YYYYMMDDTHHMMSS.NNNNNNNNNZ")
            }
        }
    }
}

impl std::error::Error for TimestampError {}

/// The UTC calendar fields of a timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CivilTime {
    pub year: u32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub nanos: u32,
}

/// A UTC time with nanoseconds, between 1970-01-01T00:00:00Z and
/// 9999-12-31T23:59:59.999999999Z, rendered as `YYYYMMDDTHHMMSS.NNNNNNNNNZ`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SpoolTimestamp {
    secs: u64,
    nanos: u32,
}

impl SpoolTimestamp {
    /// Builds a timestamp from a clock reading. Rejects a time before 1970 and a time after
    /// 9999-12-31T23:59:59.999999999Z.
    pub fn from_system_time(time: SystemTime) -> Result<Self, TimestampError> {
        let since_epoch = time
            .duration_since(UNIX_EPOCH)
            .map_err(|_| TimestampError::BeforeEpoch)?;
        Self::from_duration(since_epoch)
    }

    /// Builds a timestamp from the time since 1970-01-01T00:00:00Z.
    pub fn from_duration(since_epoch: Duration) -> Result<Self, TimestampError> {
        let secs = since_epoch.as_secs();
        if secs > MAX_SECS {
            return Err(TimestampError::AfterYear9999);
        }
        Ok(SpoolTimestamp {
            secs,
            nanos: since_epoch.subsec_nanos(),
        })
    }

    /// Returns the whole seconds since 1970-01-01T00:00:00Z.
    pub fn unix_secs(&self) -> u64 {
        self.secs
    }

    /// Returns the nanoseconds within the second, 0 to 999,999,999.
    pub fn subsec_nanos(&self) -> u32 {
        self.nanos
    }

    /// Returns the time since 1970-01-01T00:00:00Z.
    pub fn as_duration(&self) -> Duration {
        Duration::new(self.secs, self.nanos)
    }

    /// Returns the UTC calendar fields.
    pub fn civil(&self) -> CivilTime {
        let days = self.secs / SECS_PER_DAY;
        let rem = self.secs % SECS_PER_DAY;
        let (year, month, day) = civil_from_days(days);
        CivilTime {
            year,
            month,
            day,
            hour: narrow(rem / 3600),
            minute: narrow(rem % 3600 / 60),
            second: narrow(rem % 60),
            nanos: self.nanos,
        }
    }

    /// Renders the 26-character form `YYYYMMDDTHHMMSS.NNNNNNNNNZ`.
    pub fn render(&self) -> String {
        let c = self.civil();
        format!(
            "{:04}{:02}{:02}T{:02}{:02}{:02}.{:09}Z",
            c.year, c.month, c.day, c.hour, c.minute, c.second, c.nanos
        )
    }

    /// Parses the 26-character form. Accepts exactly what `render` produces and nothing else.
    pub fn parse(text: &str) -> Result<Self, TimestampError> {
        let bytes = text.as_bytes();
        if bytes.len() != TIMESTAMP_LEN {
            return Err(TimestampError::Malformed);
        }
        let year = digits(bytes, 0, 4)?;
        let month = digits(bytes, 4, 2)?;
        let day = digits(bytes, 6, 2)?;
        expect_byte(bytes, 8, b'T')?;
        let hour = digits(bytes, 9, 2)?;
        let minute = digits(bytes, 11, 2)?;
        let second = digits(bytes, 13, 2)?;
        expect_byte(bytes, 15, b'.')?;
        let nanos = digits(bytes, 16, 9)?;
        expect_byte(bytes, 25, b'Z')?;

        if !(1..=12).contains(&month)
            || day < 1
            || day > days_in_month(year, month)
            || hour > 23
            || minute > 59
            || second > 59
            || nanos >= u64::from(NANOS_PER_SEC)
        {
            return Err(TimestampError::Malformed);
        }
        let days = days_from_civil(year, month, day).ok_or(TimestampError::BeforeEpoch)?;
        let secs = days
            .checked_mul(SECS_PER_DAY)
            .and_then(|s| s.checked_add(hour * 3600 + minute * 60 + second))
            .ok_or(TimestampError::AfterYear9999)?;
        Ok(SpoolTimestamp {
            secs,
            nanos: narrow(nanos),
        })
    }
}

impl fmt::Display for SpoolTimestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render())
    }
}

/// Narrows a value that is below 2^32 by construction; saturates otherwise.
fn narrow(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Reads `len` ASCII digits at `start` as a number.
fn digits(bytes: &[u8], start: usize, len: usize) -> Result<u64, TimestampError> {
    let end = start.checked_add(len).ok_or(TimestampError::Malformed)?;
    let slice = bytes.get(start..end).ok_or(TimestampError::Malformed)?;
    let mut value: u64 = 0;
    for &byte in slice {
        if !byte.is_ascii_digit() {
            return Err(TimestampError::Malformed);
        }
        value = value * 10 + u64::from(byte - b'0');
    }
    Ok(value)
}

/// Checks that `bytes[index]` is `expected`.
fn expect_byte(bytes: &[u8], index: usize, expected: u8) -> Result<(), TimestampError> {
    match bytes.get(index) {
        Some(&byte) if byte == expected => Ok(()),
        _ => Err(TimestampError::Malformed),
    }
}

fn is_leap_year(year: u64) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn days_in_month(year: u64, month: u64) -> u64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if is_leap_year(year) => 29,
        _ => 28,
    }
}

/// Converts days since 1970-01-01 to (year, month, day) in the proleptic Gregorian calendar.
///
/// The algorithm counts from 0000-03-01, so every intermediate value is non-negative and far
/// below the range of `u64` for any day count up to year 9999.
fn civil_from_days(days: u64) -> (u32, u32, u32) {
    let z = days + DAYS_TO_UNIX_EPOCH;
    let era = z / DAYS_PER_ERA;
    let day_of_era = z % DAYS_PER_ERA;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (narrow(year), narrow(month), narrow(day))
}

/// Converts a valid (year, month, day) to days since 1970-01-01. Returns `None` for a date
/// before 1970-01-01.
fn days_from_civil(year: u64, month: u64, day: u64) -> Option<u64> {
    let year = year.checked_sub(u64::from(month <= 2))?;
    let era = year / 400;
    let year_of_era = year % 400;
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    (era * DAYS_PER_ERA + day_of_era).checked_sub(DAYS_TO_UNIX_EPOCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(secs: u64, nanos: u32) -> SpoolTimestamp {
        SpoolTimestamp::from_duration(Duration::new(secs, nanos)).unwrap()
    }

    #[test]
    fn run_id_renders_32_lowercase_hex_digits() {
        let run = RunId::from_u128(0xABCDEF);
        assert_eq!(run.to_string(), "00000000000000000000000000abcdef");
        assert_eq!(RunId::from_bytes([0xFF; 16]).to_string(), "f".repeat(32));
    }

    #[test]
    fn generated_id_has_run_hyphen_counter_form() {
        let generator = IdGenerator::new(RunId::from_u128(1));
        assert_eq!(
            generator.next().to_string(),
            "00000000000000000000000000000001-0000000000000000"
        );
        assert_eq!(
            generator.next().to_string(),
            "00000000000000000000000000000001-0000000000000001"
        );
    }

    #[test]
    fn generator_never_repeats() {
        let generator = IdGenerator::new(RunId::from_u128(7));
        let mut seen = std::collections::HashSet::new();
        for _ in 0..1000 {
            assert!(seen.insert(generator.next()));
        }
    }

    #[test]
    fn sequence_is_20_digits() {
        assert_eq!(render_sequence(42), "00000000000000000042");
        assert_eq!(render_sequence(u64::MAX), "18446744073709551615");
    }

    #[test]
    fn renders_known_instants() {
        assert_eq!(ts(0, 0).render(), "19700101T000000.000000000Z");
        assert_eq!(ts(951_782_400, 5).render(), "20000229T000000.000000005Z");
        assert_eq!(
            ts(1_000_000_000, 123_456_789).render(),
            "20010909T014640.123456789Z"
        );
        assert_eq!(
            ts(MAX_SECS, 999_999_999).render(),
            "99991231T235959.999999999Z"
        );
    }

    #[test]
    fn rejects_out_of_range_times() {
        assert_eq!(
            SpoolTimestamp::from_system_time(UNIX_EPOCH - Duration::from_nanos(1)),
            Err(TimestampError::BeforeEpoch)
        );
        assert_eq!(
            SpoolTimestamp::from_duration(Duration::new(MAX_SECS + 1, 0)),
            Err(TimestampError::AfterYear9999)
        );
        assert!(SpoolTimestamp::from_system_time(UNIX_EPOCH).is_ok());
    }

    #[test]
    fn parse_inverts_render() {
        for (secs, nanos) in [
            (0, 0),
            (951_782_400, 5),
            (1_000_000_000, 123_456_789),
            (4_102_444_800, 999_999_999),
            (MAX_SECS, 999_999_999),
        ] {
            let t = ts(secs, nanos);
            assert_eq!(SpoolTimestamp::parse(&t.render()), Ok(t));
        }
    }

    #[test]
    fn parse_rejects_malformed_text() {
        for text in [
            "",
            "19700101T000000.000000000",
            "19700101t000000.000000000Z",
            "19700101T000000,000000000Z",
            "19700230T000000.000000000Z",
            "19700101T240000.000000000Z",
            "19700101T000060.000000000Z",
            "19700001T000000.000000000Z",
            "1970010+T000000.000000000Z",
            "19700101T000000.0000000000Z",
        ] {
            assert_eq!(
                SpoolTimestamp::parse(text),
                Err(TimestampError::Malformed),
                "{text}"
            );
        }
        assert_eq!(
            SpoolTimestamp::parse("19691231T235959.999999999Z"),
            Err(TimestampError::BeforeEpoch)
        );
        assert_eq!(
            SpoolTimestamp::parse("00000101T000000.000000000Z"),
            Err(TimestampError::BeforeEpoch)
        );
    }

    #[test]
    fn leap_day_rules() {
        assert!(SpoolTimestamp::parse("19000229T000000.000000000Z").is_err());
        assert!(SpoolTimestamp::parse("20000229T000000.000000000Z").is_ok());
        assert!(SpoolTimestamp::parse("21000229T000000.000000000Z").is_err());
    }
}
