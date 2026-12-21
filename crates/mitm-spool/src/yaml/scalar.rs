//! yaml/scalar: double-quoted escaping and the key and integer rules (Requirement 5
//! criteria 3, 4, and 5).

use std::fmt;

/// The largest integer a Batch_File holds: 2^53 - 1 (Requirement 5 criterion 5).
pub const MAX_INT: u64 = 9_007_199_254_740_991;

/// The longest mapping key, in characters (Requirement 5 criterion 5).
pub const MAX_KEY_LEN: usize = 64;

/// Words that a plain key may not be, because a YAML 1.1 reader reads them as booleans or
/// null (Requirement 5 criterion 5).
const EXCLUDED_KEYS: [&str; 9] = ["y", "n", "yes", "no", "on", "off", "true", "false", "null"];

/// An integer above [`MAX_INT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntOutOfRange(pub u64);

impl fmt::Display for IntOutOfRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "integer {} is above {}", self.0, MAX_INT)
    }
}

impl std::error::Error for IntOutOfRange {}

/// Checks that `value` is in 0 to [`MAX_INT`].
pub fn check_int(value: u64) -> Result<u64, IntOutOfRange> {
    if value <= MAX_INT {
        Ok(value)
    } else {
        Err(IntOutOfRange(value))
    }
}

/// Appends a plain decimal integer, with no sign and no leading zero except for 0. A value
/// above [`MAX_INT`] is written as [`MAX_INT`], so the output is always in range.
pub fn write_int(value: u64, out: &mut Vec<u8>) {
    out.extend_from_slice(value.min(MAX_INT).to_string().as_bytes());
}

/// True when `key` may be written as a plain scalar: 1 to 64 characters, lowercase letters,
/// digits, and underscores, beginning with a lowercase letter, and not an excluded word.
pub fn is_plain_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && key.len() <= MAX_KEY_LEN
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !EXCLUDED_KEYS.contains(&key)
}

/// Appends a mapping key. A key that fits the plain rule is written plain, and any other
/// key is written double-quoted.
pub fn write_key(key: &str, out: &mut Vec<u8>) {
    if is_plain_key(key) {
        out.extend_from_slice(key.as_bytes());
    } else {
        write_string(key, out);
    }
}

/// Appends `value` as a double-quoted scalar on one line.
pub fn write_string(value: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    escape(value, out);
    out.push(b'"');
}

/// Appends the characters of `value` in order, each as the escape of Requirement 5
/// criterion 4 when it is in the table, and literally otherwise. It writes no quotes.
pub fn escape(value: &str, out: &mut Vec<u8>) {
    let mut buf = [0_u8; 4];
    for c in value.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\0' => out.extend_from_slice(b"\\0"),
            '\u{07}' => out.extend_from_slice(b"\\a"),
            '\u{08}' => out.extend_from_slice(b"\\b"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\u{0B}' => out.extend_from_slice(b"\\v"),
            '\u{0C}' => out.extend_from_slice(b"\\f"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\u{1B}' => out.extend_from_slice(b"\\e"),
            '\u{85}' => out.extend_from_slice(b"\\N"),
            '\u{2028}' => out.extend_from_slice(b"\\L"),
            '\u{2029}' => out.extend_from_slice(b"\\P"),
            '\u{00}'..='\u{1F}' | '\u{7F}'..='\u{9F}' => {
                push_hex(out, b'x', u32::from(c), 2);
            }
            '\u{FEFF}' | '\u{FFFE}' | '\u{FFFF}' => push_hex(out, b'u', u32::from(c), 4),
            _ => out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes()),
        }
    }
}

/// Appends `\`, `marker`, and `digits` uppercase hexadecimal digits of `value`.
fn push_hex(out: &mut Vec<u8>, marker: u8, value: u32, digits: u32) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push(b'\\');
    out.push(marker);
    for index in (0..digits).rev() {
        let nibble = usize::try_from((value >> (index * 4)) & 0xF).unwrap_or(0);
        out.push(HEX.get(nibble).copied().unwrap_or(b'0'));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn escaped(value: &str) -> String {
        let mut out = Vec::new();
        escape(value, &mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn quote_and_backslash_are_escaped() {
        assert_eq!(escaped("a\"b\\c"), "a\\\"b\\\\c");
    }

    #[test]
    fn named_c0_escapes() {
        assert_eq!(
            escaped("\0\u{7}\u{8}\t\n\u{B}\u{C}\r\u{1B}"),
            "\\0\\a\\b\\t\\n\\v\\f\\r\\e"
        );
    }

    #[test]
    fn other_c0_use_x_with_two_digits() {
        assert_eq!(escaped("\u{1}\u{1F}\u{10}"), "\\x01\\x1F\\x10");
    }

    #[test]
    fn c1_escapes() {
        assert_eq!(escaped("\u{7F}\u{80}\u{9F}"), "\\x7F\\x80\\x9F");
        assert_eq!(escaped("\u{85}"), "\\N");
    }

    #[test]
    fn line_and_paragraph_separators() {
        assert_eq!(escaped("\u{2028}\u{2029}"), "\\L\\P");
    }

    #[test]
    fn bom_and_noncharacters_use_u_with_four_digits() {
        assert_eq!(escaped("\u{FEFF}\u{FFFE}\u{FFFF}"), "\\uFEFF\\uFFFE\\uFFFF");
    }

    #[test]
    fn other_characters_are_literal() {
        // U+00A0 and U+00A1 follow the C1 range, U+FFFD is not in the table, and the
        // astral characters are written as themselves.
        let text = "ab \u{A0}\u{A1}é日本\u{FFFD}\u{10000}😀\u{10FFFF}'#:";
        assert_eq!(escaped(text), text);
    }

    #[test]
    fn write_string_quotes_on_one_line() {
        let mut out = Vec::new();
        write_string(&"x".repeat(5000), &mut out);
        assert_eq!(out.len(), 5002);
        assert!(!out.contains(&b'\n'));
        assert_eq!(out.first(), Some(&b'"'));
        assert_eq!(out.last(), Some(&b'"'));
    }

    #[test]
    fn plain_key_rule() {
        for key in ["kind", "a", "schema_version", "x1", "a_", "payload_file_2"] {
            assert!(is_plain_key(key), "{key}");
        }
        for key in [
            "", "Kind", "1a", "_a", "a-b", "a b", "é", "y", "n", "yes", "no", "on", "off", "true",
            "false", "null",
        ] {
            assert!(!is_plain_key(key), "{key}");
        }
        assert!(is_plain_key(&"a".repeat(64)));
        assert!(!is_plain_key(&"a".repeat(65)));
        assert!(is_plain_key("yes_"));
        assert!(is_plain_key("nullable"));
    }

    #[test]
    fn write_key_quotes_a_key_that_is_not_plain() {
        let mut out = Vec::new();
        write_key("kind", &mut out);
        assert_eq!(out, b"kind");
        out.clear();
        write_key("yes", &mut out);
        assert_eq!(out, b"\"yes\"");
    }

    #[test]
    fn integer_range() {
        assert_eq!(check_int(0), Ok(0));
        assert_eq!(check_int(MAX_INT), Ok(MAX_INT));
        assert_eq!(check_int(MAX_INT + 1), Err(IntOutOfRange(MAX_INT + 1)));
        assert_eq!(check_int(u64::MAX), Err(IntOutOfRange(u64::MAX)));
    }

    #[test]
    fn integers_are_plain_decimal_and_clamped() {
        let mut out = Vec::new();
        write_int(0, &mut out);
        out.push(b' ');
        write_int(1_000_000, &mut out);
        out.push(b' ');
        write_int(MAX_INT, &mut out);
        out.push(b' ');
        write_int(u64::MAX, &mut out);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "0 1000000 9007199254740991 9007199254740991"
        );
    }
}
