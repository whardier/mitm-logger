use std::fmt;
use std::str::FromStr;

use sha2::{Digest, Sha256};

const FINGERPRINT_BYTES: usize = 32;
const FINGERPRINT_HEX_LEN: usize = FINGERPRINT_BYTES * 2;

/// SHA-256 of the DER certificate. `Display` renders 64 lowercase hexadecimal characters
/// with no separators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CaFingerprint([u8; FINGERPRINT_BYTES]);

impl CaFingerprint {
    /// Hashes certificate DER bytes.
    pub fn from_der(der: &[u8]) -> Self {
        CaFingerprint(Sha256::digest(der).into())
    }

    /// The raw 32 digest bytes.
    pub fn as_bytes(&self) -> &[u8; FINGERPRINT_BYTES] {
        &self.0
    }
}

impl fmt::Display for CaFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in &self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Why a string is not a canonical fingerprint rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseFingerprintError {
    /// The string is not exactly 64 characters long.
    Length { found: usize },
    /// The string holds a character other than `0-9` and `a-f`.
    InvalidCharacter { index: usize },
}

impl fmt::Display for ParseFingerprintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseFingerprintError::Length { found } => write!(
                f,
                "fingerprint must be {FINGERPRINT_HEX_LEN} hexadecimal characters, found {found}"
            ),
            ParseFingerprintError::InvalidCharacter { index } => write!(
                f,
                "fingerprint has a character at position {index} that is not 0-9 or a-f"
            ),
        }
    }
}

impl std::error::Error for ParseFingerprintError {}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

impl FromStr for CaFingerprint {
    type Err = ParseFingerprintError;

    /// Parses exactly the form that `Display` writes: 64 lowercase hexadecimal characters.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let bytes = text.as_bytes();
        if bytes.len() != FINGERPRINT_HEX_LEN {
            return Err(ParseFingerprintError::Length { found: bytes.len() });
        }
        let mut out = [0u8; FINGERPRINT_BYTES];
        let (pairs, _) = bytes.as_chunks::<2>();
        for (slot, (pair_index, pair)) in out.iter_mut().zip(pairs.iter().enumerate()) {
            let high = hex_value(pair[0]).ok_or(ParseFingerprintError::InvalidCharacter {
                index: pair_index * 2,
            })?;
            let low = hex_value(pair[1]).ok_or(ParseFingerprintError::InvalidCharacter {
                index: pair_index * 2 + 1,
            })?;
            *slot = (high << 4) | low;
        }
        Ok(CaFingerprint(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vector_for_empty_input() {
        let fingerprint = CaFingerprint::from_der(b"");
        assert_eq!(
            fingerprint.to_string(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn parse_round_trips_display() {
        let fingerprint = CaFingerprint::from_der(b"certificate");
        let parsed: CaFingerprint = fingerprint.to_string().parse().expect("canonical form");
        assert_eq!(parsed, fingerprint);
    }

    #[test]
    fn parse_rejects_wrong_length_and_non_canonical_characters() {
        assert_eq!(
            "abc".parse::<CaFingerprint>(),
            Err(ParseFingerprintError::Length { found: 3 })
        );
        let upper = "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855";
        assert_eq!(
            upper.parse::<CaFingerprint>(),
            Err(ParseFingerprintError::InvalidCharacter { index: 0 })
        );
    }
}
