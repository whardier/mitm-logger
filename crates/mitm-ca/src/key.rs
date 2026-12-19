use std::fmt;

use crate::fingerprint::CaFingerprint;

/// The CA private key. It prints as `CaKey(<redacted>)` and has no `Display`.
pub struct CaKey {
    key_pair: rcgen::KeyPair,
}

impl CaKey {
    /// Wraps a key pair. Only this crate constructs a `CaKey`.
    #[allow(dead_code)] // Used by generation and loading, added in later tasks.
    pub(crate) fn new(key_pair: rcgen::KeyPair) -> Self {
        CaKey { key_pair }
    }

    /// The underlying key pair, for signing leaf certificates inside this crate.
    #[allow(dead_code)] // Used by generation and loading, added in later tasks.
    pub(crate) fn key_pair(&self) -> &rcgen::KeyPair {
        &self.key_pair
    }
}

impl fmt::Debug for CaKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CaKey(<redacted>)")
    }
}

/// A CA that passed every load check.
#[derive(Debug)]
pub struct LoadedCa {
    /// DER encoding of the CA certificate.
    pub cert_der: Vec<u8>,
    /// The CA private key.
    pub key: CaKey,
    /// SHA-256 fingerprint of `cert_der`.
    pub fingerprint: CaFingerprint,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_shows_key_material() {
        let key_pair = rcgen::KeyPair::generate().expect("generate test key");
        let key = CaKey::new(key_pair);
        assert_eq!(format!("{key:?}"), "CaKey(<redacted>)");
        assert_eq!(format!("{key:#?}"), "CaKey(<redacted>)");
    }
}
