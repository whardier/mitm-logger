//! Property 7: Fingerprint rendering is canonical.
//!
//! **Validates: Requirements 4.1**

use mitm_ca::CaFingerprint;
use proptest::prelude::*;
use sha2::{Digest, Sha256};

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Reference rendering, written independently of `CaFingerprint`'s `Display`.
fn reference_hex(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

proptest! {
    #[test]
    fn rendering_is_canonical(der in proptest::collection::vec(any::<u8>(), 0..4096)) {
        let fingerprint = CaFingerprint::from_der(&der);
        let rendered = fingerprint.to_string();

        prop_assert_eq!(rendered.len(), 64);
        prop_assert!(rendered
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));

        let expected = reference_hex(Sha256::digest(&der).as_slice());
        prop_assert_eq!(&rendered, &expected);

        let parsed: CaFingerprint = rendered.parse().expect("canonical rendering parses");
        prop_assert_eq!(parsed, fingerprint);
    }
}
