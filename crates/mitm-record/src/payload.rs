//! Captured payloads, their spill identifiers, and the tags of their Payload_Files
//! (Requirements 5 and 8 of the spool spec).

use bytes::Bytes;

use crate::ids::GeneratedId;

/// The identifier of one Spill_File, which the Spool_Writer creates and names. It is a
/// generated id, so it is unique across runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SpillId(GeneratedId);

impl SpillId {
    /// Wraps a generated identifier.
    pub fn new(id: GeneratedId) -> Self {
        SpillId(id)
    }

    /// Returns the generated identifier.
    pub fn id(&self) -> GeneratedId {
        self.0
    }
}

/// One captured payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    /// Valid UTF-8, at most the Inline_Payload_Limit.
    Utf8(String),
    /// Not valid UTF-8, at most the Inline_Payload_Limit.
    Base64(Bytes),
    /// Larger than the Inline_Payload_Limit. The bytes are in a Spill_File that the
    /// Spool_Writer created, and `len` is its length.
    Spilled {
        /// The Spill_File that holds the bytes.
        spill: SpillId,
        /// The number of captured bytes.
        len: u64,
    },
}

impl Payload {
    /// Builds the inline form of `bytes`: `Utf8` when they are valid UTF-8 and `Base64`
    /// otherwise. The caller has already checked the Inline_Payload_Limit.
    pub fn inline(bytes: &[u8]) -> Self {
        match std::str::from_utf8(bytes) {
            Ok(text) => Payload::Utf8(text.to_owned()),
            Err(_) => Payload::Base64(Bytes::copy_from_slice(bytes)),
        }
    }

    /// Returns the number of captured bytes.
    pub fn len(&self) -> u64 {
        match self {
            Payload::Utf8(text) => u64::try_from(text.len()).unwrap_or(u64::MAX),
            Payload::Base64(bytes) => u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            Payload::Spilled { len, .. } => *len,
        }
    }

    /// Returns true when the payload has no bytes.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The tag in a Payload_File name, `<Record_Identifier>_<tag>.bin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PayloadTag {
    /// A request body.
    Req,
    /// A response body.
    Res,
    /// A WebSocket or SSE payload.
    Payload,
    /// A decoded body field.
    Decoded,
    /// Trailing bytes of a close record.
    Trailing,
    /// Bytes that could not be decoded.
    Undecoded,
    /// Request body bytes that arrived late.
    Late,
}

impl PayloadTag {
    /// Every tag, in the order of the design's identifier table.
    pub const ALL: [PayloadTag; 7] = [
        PayloadTag::Req,
        PayloadTag::Res,
        PayloadTag::Payload,
        PayloadTag::Decoded,
        PayloadTag::Trailing,
        PayloadTag::Undecoded,
        PayloadTag::Late,
    ];

    /// Returns the fixed string that appears in the file name.
    pub fn as_str(&self) -> &'static str {
        match self {
            PayloadTag::Req => "req",
            PayloadTag::Res => "res",
            PayloadTag::Payload => "payload",
            PayloadTag::Decoded => "decoded",
            PayloadTag::Trailing => "trailing",
            PayloadTag::Undecoded => "undecoded",
            PayloadTag::Late => "late",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{IdGenerator, RunId};
    use crate::test_samples::samples;

    #[test]
    fn tags_are_the_fixed_strings() {
        let names: Vec<&str> = PayloadTag::ALL.iter().map(PayloadTag::as_str).collect();
        assert_eq!(
            names,
            [
                "req",
                "res",
                "payload",
                "decoded",
                "trailing",
                "undecoded",
                "late"
            ]
        );
    }

    #[test]
    fn inline_picks_utf8_or_base64() {
        assert_eq!(Payload::inline(b""), Payload::Utf8(String::new()));
        assert!(matches!(Payload::inline(&[0xc0]), Payload::Base64(_)));
    }

    #[test]
    fn spilled_len_is_reported() {
        let generator = IdGenerator::new(RunId::from_u128(7));
        let payload = Payload::Spilled {
            spill: SpillId::new(generator.next()),
            len: 5_000_000,
        };
        assert_eq!(payload.len(), 5_000_000);
        assert!(!payload.is_empty());
    }

    #[test]
    fn inline_keeps_length_and_form() {
        for input in samples() {
            let payload = Payload::inline(&input);
            assert_eq!(payload.len(), input.len() as u64);
            assert_eq!(
                matches!(payload, Payload::Utf8(_)),
                std::str::from_utf8(&input).is_ok()
            );
        }
    }
}
