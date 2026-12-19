//! Byte classes of RFC 9110 and RFC 9112.
//!
//! Each function takes one byte and answers whether it belongs to the class.
//! The classes are the ones the head scanner and body decoder test.

// `is_ctl` and `is_hex_digit` have no caller outside tests yet; remove this allow
// once every class has a caller.
#![allow(dead_code)]

/// Space, 0x20.
pub(crate) const SP: u8 = b' ';
/// Horizontal tab, 0x09.
pub(crate) const HTAB: u8 = b'\t';

/// Space or horizontal tab (RFC 9110 `OWS` member).
pub(crate) fn is_ows(b: u8) -> bool {
    b == SP || b == HTAB
}

/// RFC 9110 section 5.6.2 `tchar`: a byte allowed in a `token`.
pub(crate) fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// RFC 9110 `VCHAR`: visible ASCII, 0x21 to 0x7E.
pub(crate) fn is_vchar(b: u8) -> bool {
    (0x21..=0x7E).contains(&b)
}

/// RFC 9110 `obs-text`: 0x80 to 0xFF.
pub(crate) fn is_obs_text(b: u8) -> bool {
    b >= 0x80
}

/// RFC 9110 `field-vchar`: `VCHAR` or `obs-text`.
pub(crate) fn is_field_vchar(b: u8) -> bool {
    is_vchar(b) || is_obs_text(b)
}

/// RFC 5234 `CTL`: 0x00 to 0x1F and 0x7F.
pub(crate) fn is_ctl(b: u8) -> bool {
    b < 0x20 || b == 0x7F
}

/// A byte allowed inside a field value: `field-vchar`, SP, or HTAB.
pub(crate) fn is_field_value_byte(b: u8) -> bool {
    is_field_vchar(b) || is_ows(b)
}

/// ASCII hexadecimal digit, either case.
pub(crate) fn is_hex_digit(b: u8) -> bool {
    b.is_ascii_hexdigit()
}

/// ASCII decimal digit.
pub(crate) fn is_digit(b: u8) -> bool {
    b.is_ascii_digit()
}

/// The value of a hexadecimal digit, or `None` for any other byte.
pub(crate) fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b.wrapping_sub(b'0')),
        b'a'..=b'f' => Some(b.wrapping_sub(b'a').saturating_add(10)),
        b'A'..=b'F' => Some(b.wrapping_sub(b'A').saturating_add(10)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tchar_matches_rfc_9110_definition() {
        let specials = b"!#$%&'*+-.^_`|~";
        for b in 0..=u8::MAX {
            let expected = b.is_ascii_alphanumeric() || specials.contains(&b);
            assert_eq!(is_tchar(b), expected, "byte {b:#04x}");
        }
        assert!(!is_tchar(b':'));
        assert!(!is_tchar(SP));
        assert!(!is_tchar(0x80));
    }

    #[test]
    fn vchar_obs_text_and_field_vchar_boundaries() {
        assert!(!is_vchar(0x20));
        assert!(is_vchar(0x21));
        assert!(is_vchar(0x7E));
        assert!(!is_vchar(0x7F));
        assert!(!is_obs_text(0x7F));
        assert!(is_obs_text(0x80));
        assert!(is_obs_text(0xFF));
        assert!(is_field_vchar(0x21) && is_field_vchar(0xFF));
        assert!(!is_field_vchar(SP) && !is_field_vchar(HTAB) && !is_field_vchar(0x7F));
    }

    #[test]
    fn ctl_and_whitespace_classes() {
        assert!(is_ctl(0x00) && is_ctl(0x1F) && is_ctl(0x7F));
        assert!(!is_ctl(0x20) && !is_ctl(0x7E) && !is_ctl(0x80));
        assert!(is_ctl(HTAB));
        assert!(is_ows(SP) && is_ows(HTAB) && !is_ows(b'\r'));
        assert!(is_field_value_byte(SP) && is_field_value_byte(HTAB));
        assert!(is_field_value_byte(0x80));
        assert!(!is_field_value_byte(b'\r') && !is_field_value_byte(0x7F));
        assert!(!is_field_value_byte(0x00));
    }

    #[test]
    fn digit_classes() {
        assert!(is_digit(b'0') && is_digit(b'9'));
        assert!(!is_digit(b'a') && !is_digit(b'/') && !is_digit(b':'));
        for b in 0..=u8::MAX {
            assert_eq!(is_hex_digit(b), hex_value(b).is_some(), "byte {b:#04x}");
        }
        assert_eq!(hex_value(b'0'), Some(0));
        assert_eq!(hex_value(b'9'), Some(9));
        assert_eq!(hex_value(b'a'), Some(10));
        assert_eq!(hex_value(b'F'), Some(15));
        assert_eq!(hex_value(b'g'), None);
        assert!(!is_hex_digit(b'G') && !is_hex_digit(b'@') && !is_hex_digit(b'`'));
    }

    #[test]
    fn tchar_excludes_delimiters_and_control_bytes() {
        for b in b"\"(),/:;<=>?@[\\]{} \t" {
            assert!(!is_tchar(*b), "delimiter {:?}", *b as char);
        }
        assert!(!is_tchar(0x00) && !is_tchar(0x1F) && !is_tchar(0x7F) && !is_tchar(0xFF));
        assert!(is_tchar(b'0') && is_tchar(b'z') && is_tchar(b'A') && is_tchar(b'~'));
    }

    #[test]
    fn ows_is_only_space_and_tab() {
        for b in 0..=u8::MAX {
            assert_eq!(is_ows(b), b == b' ' || b == b'\t', "byte {b:#04x}");
        }
        assert_eq!((SP, HTAB), (0x20, 0x09));
    }

    #[test]
    fn classes_agree_with_their_definitions_for_every_byte() {
        for b in 0..=u8::MAX {
            assert_eq!(is_vchar(b), (0x21..=0x7E).contains(&b), "vchar {b:#04x}");
            assert_eq!(is_obs_text(b), b >= 0x80, "obs-text {b:#04x}");
            assert_eq!(is_ctl(b), b <= 0x1F || b == 0x7F, "ctl {b:#04x}");
            assert_eq!(
                is_field_value_byte(b),
                b == 0x09 || (0x20..=0xFF).contains(&b) && b != 0x7F,
                "field value {b:#04x}"
            );
            assert_eq!(is_digit(b), matches!(b, 0x30..=0x39), "digit {b:#04x}");
        }
    }

    #[test]
    fn hex_value_covers_every_digit_and_rejects_neighbors() {
        for (index, b) in b"0123456789abcdef".iter().enumerate() {
            assert_eq!(hex_value(*b), u8::try_from(index).ok());
        }
        for (index, b) in b"ABCDEF".iter().enumerate() {
            assert_eq!(hex_value(*b), u8::try_from(index + 10).ok());
        }
        for b in [b'/', b':', b'@', b'G', b'`', b'g', 0x00, 0xFF] {
            assert_eq!(hex_value(b), None, "byte {b:#04x}");
        }
    }
}
