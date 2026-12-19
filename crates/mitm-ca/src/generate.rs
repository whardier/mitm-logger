//! Key and certificate generation for the root CA. Pure computation: no filesystem access.

use std::fmt;
use std::time::SystemTime;

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair, KeyUsagePurpose,
    SerialNumber,
};
use sha2::{Digest, Sha256};
use time::{Month, OffsetDateTime};

use crate::fingerprint::CaFingerprint;
use crate::key::CaKey;

/// Years of validity of a generated CA certificate.
const CA_VALIDITY_YEARS: i32 = 10;
/// Serial number length in bytes. RFC 5280 allows at most 20.
const SERIAL_BYTES: usize = 16;
/// Common name of the generated CA certificate.
const CA_COMMON_NAME: &str = "MITM Logger Local CA";

/// A freshly generated CA, before it is persisted.
pub(crate) struct GeneratedCa {
    /// The CA private key. `init_ca` persists the PEM forms only; tests read this one.
    #[allow(dead_code)]
    pub(crate) key: CaKey,
    /// PKCS#8 PEM encoding of the private key, for the key file.
    pub(crate) key_pem: String,
    /// DER encoding of the self-signed certificate.
    pub(crate) cert_der: Vec<u8>,
    /// PEM encoding of the certificate, for the certificate file.
    pub(crate) cert_pem: String,
    /// SHA-256 fingerprint of `cert_der`.
    pub(crate) fingerprint: CaFingerprint,
}

impl fmt::Debug for GeneratedCa {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeneratedCa")
            .field("key", &"<redacted>")
            .field("cert_der_len", &self.cert_der.len())
            .field("fingerprint", &self.fingerprint)
            .finish()
    }
}

/// The instant `years` calendar years after `start`. A 29 February start that lands in a
/// non-leap year is clamped to 28 February.
pub(crate) fn add_calendar_years(
    start: OffsetDateTime,
    years: i32,
) -> Result<OffsetDateTime, String> {
    let target_year = start
        .year()
        .checked_add(years)
        .ok_or_else(|| "certificate expiry year overflows".to_owned())?;
    let is_leap_day = start.month() == Month::February && start.day() == 29;
    let day = if is_leap_day && !time::util::is_leap_year(target_year) {
        28
    } else {
        start.day()
    };
    // Set the day to 1 while changing the year so that no intermediate date is invalid.
    start
        .replace_day(1)
        .and_then(|date| date.replace_year(target_year))
        .and_then(|date| date.replace_day(day))
        .map_err(|error| format!("certificate expiry date is out of range: {error}"))
}

/// A random serial number. It is the SHA-256 of a throwaway random key's PKCS#8 encoding,
/// truncated, with the top bit cleared so that the encoded integer stays positive.
fn random_serial() -> Result<SerialNumber, String> {
    let entropy = KeyPair::generate().map_err(|error| format!("serial entropy: {error}"))?;
    let digest = Sha256::digest(entropy.serialized_der());
    let mut bytes = [0_u8; SERIAL_BYTES];
    bytes.copy_from_slice(&digest[..SERIAL_BYTES]);
    bytes[0] &= 0x7f;
    if bytes[0] == 0 {
        // Avoid a leading zero byte, which DER would strip and so shorten the serial.
        bytes[0] = 0x01;
    }
    Ok(SerialNumber::from_slice(&bytes))
}

/// Generates an ECDSA P-256 key and a self-signed CA certificate that is valid from `now`
/// for ten calendar years. The error is a human-readable cause for `CaError::Generate`.
pub(crate) fn generate_ca(now: SystemTime) -> Result<GeneratedCa, String> {
    let not_before = OffsetDateTime::from(now);
    let not_after = add_calendar_years(not_before, CA_VALIDITY_YEARS)?;

    let key_pair = KeyPair::generate().map_err(|error| format!("key generation: {error}"))?;

    let mut params = CertificateParams::default();
    params.not_before = not_before;
    params.not_after = not_after;
    params.serial_number = Some(random_serial()?);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, CA_COMMON_NAME);
    params.distinguished_name = name;

    let certificate = params
        .self_signed(&key_pair)
        .map_err(|error| format!("certificate signing: {error}"))?;
    let cert_der = certificate.der().to_vec();
    let cert_pem = certificate.pem();
    let key_pem = key_pair.serialize_pem();
    let fingerprint = CaFingerprint::from_der(&cert_der);

    Ok(GeneratedCa {
        key: CaKey::new(key_pair),
        key_pem,
        cert_der,
        cert_pem,
        fingerprint,
    })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use x509_parser::prelude::{FromDer, X509Certificate};

    use super::*;

    fn utc(year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> OffsetDateTime {
        let month = Month::try_from(month).expect("month");
        time::Date::from_calendar_date(year, month, day)
            .expect("date")
            .with_hms(hour, minute, second)
            .expect("time")
            .assume_utc()
    }

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn expiry_is_ten_years_later_with_leap_day_clamped() {
        let leap = utc(2024, 2, 29, 12, 30, 45);
        let clamped = add_calendar_years(leap, 10).expect("add years");
        assert_eq!(clamped, utc(2034, 2, 28, 12, 30, 45));

        let leap_to_leap = add_calendar_years(leap, 4).expect("add years");
        assert_eq!(leap_to_leap, utc(2028, 2, 29, 12, 30, 45));

        let ordinary = utc(2025, 12, 31, 23, 59, 59);
        assert_eq!(
            add_calendar_years(ordinary, 10).expect("add years"),
            utc(2035, 12, 31, 23, 59, 59)
        );
    }

    #[test]
    fn generated_certificate_is_a_ca_valid_for_ten_years() {
        // 2024-02-29 12:00:00 UTC
        let now = at(1_709_208_000);
        let generated = generate_ca(now).expect("generate");

        let (rest, cert) = X509Certificate::from_der(&generated.cert_der).expect("parse");
        assert!(rest.is_empty());
        assert_eq!(cert.validity().not_before.timestamp(), 1_709_208_000);
        let expected_after = utc(2034, 2, 28, 12, 0, 0).unix_timestamp();
        assert_eq!(cert.validity().not_after.timestamp(), expected_after);

        let constraints = cert
            .basic_constraints()
            .expect("basic constraints lookup")
            .expect("basic constraints present");
        assert!(constraints.value.ca);
        let usage = cert
            .key_usage()
            .expect("key usage lookup")
            .expect("key usage present");
        assert!(usage.value.key_cert_sign());
        assert!(usage.value.crl_sign());
        assert!(!usage.value.digital_signature());

        assert_eq!(
            generated.fingerprint,
            CaFingerprint::from_der(&generated.cert_der)
        );
        assert!(
            generated
                .cert_pem
                .starts_with("-----BEGIN CERTIFICATE-----")
        );
        assert!(generated.key_pem.starts_with("-----BEGIN PRIVATE KEY-----"));
    }

    #[test]
    fn certificate_public_key_matches_the_private_key() {
        use rcgen::PublicKeyData;

        let generated = generate_ca(at(1_700_000_000)).expect("generate");
        let (_, cert) = X509Certificate::from_der(&generated.cert_der).expect("parse");
        assert_eq!(
            cert.public_key().subject_public_key.data.as_ref(),
            generated.key.key_pair().der_bytes()
        );
    }

    #[test]
    fn serials_differ_between_generations_and_are_positive() {
        let first = generate_ca(at(1_700_000_000)).expect("generate");
        let second = generate_ca(at(1_700_000_000)).expect("generate");
        let (_, first_cert) = X509Certificate::from_der(&first.cert_der).expect("parse");
        let (_, second_cert) = X509Certificate::from_der(&second.cert_der).expect("parse");
        assert_ne!(first_cert.raw_serial(), second_cert.raw_serial());
        assert!(first_cert.raw_serial()[0] & 0x80 == 0);
        assert!(first.fingerprint != second.fingerprint);
    }

    #[test]
    fn generated_debug_hides_key_material() {
        let generated = generate_ca(at(1_700_000_000)).expect("generate");
        let rendered = format!("{generated:?}");
        assert!(!rendered.contains("PRIVATE KEY"));
        assert!(rendered.contains("<redacted>"));
    }
}
