//! Property 2: A generated CA is a valid, persisted, self-consistent CA.
//!
//! **Validates: Requirements 3.1**

use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use mitm_ca::{CaPaths, init_ca};
use mitm_testkit::{FakeClock, MemFs};
use proptest::prelude::*;
use rcgen::PublicKeyData;
use sha2::{Digest, Sha256};
use time::{Month, OffsetDateTime};
use x509_parser::extensions::ParsedExtension;
use x509_parser::prelude::{FromDer, X509Certificate};

/// 2000-01-01 and 2080-01-01 in Unix seconds.
const MIN_SECONDS: u64 = 946_684_800;
const MAX_SECONDS: u64 = 3_471_292_800;

/// Reference lower-case hex, independent of `CaFingerprint`.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Expected expiry: same instant ten calendar years on, 29 February clamped to 28.
fn expected_not_after(start: OffsetDateTime) -> i64 {
    let year = start.year() + 10;
    let day = if start.month() == Month::February && start.day() == 29 {
        28
    } else {
        start.day()
    };
    let date = time::Date::from_calendar_date(year, start.month(), day).expect("valid date");
    date.with_time(start.time()).assume_utc().unix_timestamp()
}

fn run(seconds: u64, dir: &str) -> Result<(), TestCaseError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let fs = MemFs::new();
    let clock = FakeClock::new(UNIX_EPOCH + Duration::from_secs(seconds));
    let paths = CaPaths::new(Path::new(dir));
    let fingerprint = runtime
        .block_on(init_ca(&fs, &clock, &paths))
        .map_err(|error| TestCaseError::fail(format!("init_ca failed: {error}")))?;

    prop_assert_eq!(fs.mode(&paths.key_file), Some(0o600));

    let cert_pem = fs.contents(&paths.cert_file).expect("certificate file");
    let (_, pem) = x509_parser::pem::parse_x509_pem(&cert_pem).expect("certificate pem");
    let (_, cert) = X509Certificate::from_der(&pem.contents).expect("certificate der");

    // CA with keyCertSign.
    let basic = cert
        .basic_constraints()
        .expect("basic constraints parse")
        .expect("basic constraints present");
    prop_assert!(basic.value.ca);
    let usage = cert
        .extensions()
        .iter()
        .find_map(|extension| match extension.parsed_extension() {
            ParsedExtension::KeyUsage(usage) => Some(*usage),
            _ => None,
        })
        .expect("key usage present");
    prop_assert!(usage.key_cert_sign());

    // Validity window.
    let start = OffsetDateTime::from_unix_timestamp(seconds as i64).expect("start");
    prop_assert_eq!(cert.validity().not_before.timestamp(), seconds as i64);
    prop_assert_eq!(
        cert.validity().not_after.timestamp(),
        expected_not_after(start)
    );

    // Public key matches the key file.
    let key_text =
        String::from_utf8(fs.contents(&paths.key_file).expect("key file")).expect("utf8");
    let key_pair = rcgen::KeyPair::from_pem(&key_text).expect("key pem");
    prop_assert_eq!(
        key_pair.der_bytes(),
        cert.public_key().subject_public_key.data.as_ref()
    );

    // Fingerprint is SHA-256 of the DER, lower-case hex.
    prop_assert_eq!(
        fingerprint.to_string(),
        hex(Sha256::digest(&pem.contents).as_slice())
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn generated_ca_is_valid_persisted_and_self_consistent(
        seconds in MIN_SECONDS..MAX_SECONDS,
        dir in "/[a-z]{1,8}(/[a-z]{1,8}){0,3}",
    ) {
        run(seconds, &dir)?;
    }

    /// Dates on and around 29 February exercise the leap-day clamp.
    #[test]
    fn leap_day_start_clamps_to_28_february(
        year in 2000_i32..2076,
        offset in 0_u64..86_400,
    ) {
        prop_assume!(time::util::is_leap_year(year));
        let date = time::Date::from_calendar_date(year, Month::February, 29).expect("leap day");
        let seconds = date.midnight().assume_utc().unix_timestamp() as u64 + offset;
        run(seconds, "/state/ca")?;
    }
}
