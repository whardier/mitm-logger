//! A captured byte string that is not a payload: a header name or value, a request target, a
//! reason phrase, a close reason, or GOAWAY debug data (Requirement 5 criterion 12 of the
//! spool spec).

use bytes::Bytes;

/// A captured byte string. It is `Utf8` when the bytes are valid UTF-8, and otherwise `Bytes`,
/// which the Element writes as labelled base64 (`{encoding: "base64", data: ...}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Text {
    /// Valid UTF-8, written as a string.
    Utf8(String),
    /// Not valid UTF-8, written as labelled base64 that decodes to exactly these bytes.
    Bytes(Bytes),
}

impl Text {
    /// Chooses `Utf8` when `bytes` is valid UTF-8 (including the empty string) and `Bytes`
    /// otherwise, so every byte string has exactly one form.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        match std::str::from_utf8(bytes) {
            Ok(text) => Text::Utf8(text.to_owned()),
            Err(_) => Text::Bytes(Bytes::copy_from_slice(bytes)),
        }
    }

    /// Returns exactly the captured bytes.
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Text::Utf8(text) => text.as_bytes(),
            Text::Bytes(bytes) => bytes,
        }
    }

    /// Returns the number of captured bytes.
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    /// Returns true when no bytes were captured.
    pub fn is_empty(&self) -> bool {
        self.as_bytes().is_empty()
    }
}

/// One header field, Trailer field, or HTTP/2 setting-like pair, in received order. Name case
/// and repeated fields are kept by the list that holds the fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// The field name as received.
    pub name: Text,
    /// The field value as received.
    pub value: Text,
}

impl Field {
    /// Builds a field from the received name and value bytes.
    pub fn from_bytes(name: &[u8], value: &[u8]) -> Self {
        Field {
            name: Text::from_bytes(name),
            value: Text::from_bytes(value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_samples::samples;

    #[test]
    fn valid_utf8_and_empty_are_utf8() {
        assert_eq!(Text::from_bytes(b""), Text::Utf8(String::new()));
        assert_eq!(
            Text::from_bytes("h\u{e9}llo".as_bytes()),
            Text::Utf8("h\u{e9}llo".to_owned())
        );
    }

    #[test]
    fn invalid_utf8_is_bytes() {
        let text = Text::from_bytes(&[0xff, 0xfe, b'a']);
        assert_eq!(text, Text::Bytes(Bytes::from_static(&[0xff, 0xfe, b'a'])));
        assert_eq!(text.len(), 3);
        assert!(!text.is_empty());
    }

    #[test]
    fn field_keeps_name_and_value() {
        let field = Field::from_bytes(b"X-A", &[0x80]);
        assert_eq!(field.name, Text::Utf8("X-A".to_owned()));
        assert_eq!(field.value, Text::Bytes(Bytes::from_static(&[0x80])));
    }

    #[test]
    fn text_round_trips_bytes_and_picks_form() {
        for input in samples() {
            let text = Text::from_bytes(&input);
            assert_eq!(text.as_bytes(), input.as_slice());
            assert_eq!(
                matches!(text, Text::Utf8(_)),
                std::str::from_utf8(&input).is_ok()
            );
        }
    }
}
