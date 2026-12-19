//! Choosing the body framing from a head and its paired request.
//!
//! `choose_framing` follows RFC 9112 section 6.3 in the order the design gives
//! under "Body framing". It is a pure function of the head's fields: it holds no
//! state and never looks at body bytes.

// The caller (the two-direction parser) arrives in a later task of the spec;
// remove this allow once `parser.rs` uses everything here.

use crate::event::{
    Anomaly, AnomalyKind, BodyFraming, Direction, ErrorKind, Field, MessageRef, ParseError, Version,
};
use crate::token::is_ows;

/// How the request method of a message affects framing. Methods are compared
/// case-sensitively, as RFC 9110 section 9.1 requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MethodClass {
    Head,
    Connect,
    Other,
}

impl MethodClass {
    /// Classify a request method token.
    pub(crate) fn from_method(method: &[u8]) -> Self {
        match method {
            b"HEAD" => MethodClass::Head,
            b"CONNECT" => MethodClass::Connect,
            _ => MethodClass::Other,
        }
    }
}

/// One header field with the stream offsets the framing decision reports.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FramingField<'a> {
    pub(crate) field: &'a Field,
    /// Stream offset of the first byte of the field name.
    pub(crate) name_offset: u64,
    /// Stream offset of the first byte of the field value (the first byte after
    /// the colon and its optional whitespace; for an empty value, the byte
    /// where the value would start).
    pub(crate) value_offset: u64,
}

/// Everything `choose_framing` looks at.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FramingInput<'a> {
    /// The message being framed. Its direction decides request or response rules.
    pub(crate) message: MessageRef,
    pub(crate) version: Version,
    /// The status code of a response, `None` for a request.
    pub(crate) status: Option<u16>,
    /// For a response, the method class of the paired request (`Other` when no
    /// request is known). Ignored for a request.
    pub(crate) request_method: MethodClass,
    /// The header fields in received order.
    pub(crate) fields: &'a [FramingField<'a>],
}

/// The framing of one message and the anomalies found while choosing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FramingOutcome {
    pub(crate) framing: BodyFraming,
    pub(crate) anomalies: Vec<Anomaly>,
}

/// Choose the body framing, or report the error that leaves it undeterminable.
pub(crate) fn choose_framing(input: &FramingInput<'_>) -> Result<FramingOutcome, ParseError> {
    let ctx = Ctx { input };
    let is_request = input.status.is_none();
    let never_has_body = !is_request && response_never_has_body(input);

    let cl_fields: Vec<&FramingField<'_>> = input
        .fields
        .iter()
        .filter(|f| name_is(f, b"content-length"))
        .collect();
    let te_fields: Vec<&FramingField<'_>> = input
        .fields
        .iter()
        .filter(|f| name_is(f, b"transfer-encoding"))
        .collect();

    if never_has_body {
        return ctx.no_body(&cl_fields, &te_fields);
    }

    // Whitespace before the colon of a framing field: peers disagree on what it
    // means, so the framing cannot be certain.
    if let Some(f) = input.fields.iter().find(|f| {
        (name_is(f, b"content-length") || name_is(f, b"transfer-encoding"))
            && f.field.name.last().is_some_and(|b| is_ows(*b))
    }) {
        return Err(ctx.error(ErrorKind::AmbiguousFramingField, f.name_offset));
    }

    let mut anomalies = Vec::new();

    if let Some(first_te) = te_fields.first() {
        if input.version == Version::Http10 {
            return Err(ctx.error(ErrorKind::AmbiguousFramingField, first_te.name_offset));
        }
        if ends_in_chunked(&te_fields) {
            if let Some(first_cl) = cl_fields.first() {
                let second = first_cl.name_offset.max(first_te.name_offset);
                return Err(ctx.error(ErrorKind::ContentLengthWithChunked, second));
            }
            return Ok(FramingOutcome {
                framing: BodyFraming::Chunked,
                anomalies,
            });
        }
        if is_request {
            let offset = te_fields
                .last()
                .map_or(first_te.value_offset, |f| f.value_offset);
            return Err(ctx.error(ErrorKind::UnsupportedTransferEncoding, offset));
        }
        if let Some(first_cl) = cl_fields.first() {
            anomalies.push(ctx.anomaly(AnomalyKind::ContentLengthIgnored, first_cl.name_offset));
        }
        return Ok(FramingOutcome {
            framing: BodyFraming::UntilClose,
            anomalies,
        });
    }

    if !cl_fields.is_empty() {
        let mut first: Option<u64> = None;
        let mut repeated_reported = false;
        for f in &cl_fields {
            let value = match parse_content_length(&f.field.value) {
                Some(v) => v,
                None => return Err(ctx.error(ErrorKind::InvalidContentLength, f.value_offset)),
            };
            match first {
                None => first = Some(value),
                Some(expected) if expected != value => {
                    return Err(ctx.error(ErrorKind::ConflictingContentLength, f.value_offset));
                }
                Some(_) => {
                    if !repeated_reported {
                        repeated_reported = true;
                        anomalies
                            .push(ctx.anomaly(AnomalyKind::RepeatedContentLength, f.value_offset));
                    }
                }
            }
        }
        return match first {
            Some(n) => Ok(FramingOutcome {
                framing: BodyFraming::ContentLength(n),
                anomalies,
            }),
            // `cl_fields` is non-empty, so a first value always exists.
            None => Err(ctx.error(ErrorKind::Internal, 0)),
        };
    }

    // Neither header: a request has no body, and a response ends at close.
    let framing = if is_request {
        BodyFraming::None
    } else {
        BodyFraming::UntilClose
    };
    Ok(FramingOutcome { framing, anomalies })
}

struct Ctx<'a, 'b> {
    input: &'a FramingInput<'b>,
}

impl Ctx<'_, '_> {
    fn direction(&self) -> Direction {
        self.input.message.direction
    }

    fn error(&self, kind: ErrorKind, offset: u64) -> ParseError {
        ParseError {
            direction: self.direction(),
            offset,
            kind,
        }
    }

    fn anomaly(&self, kind: AnomalyKind, offset: u64) -> Anomaly {
        Anomaly {
            direction: self.direction(),
            ordinal: self.input.message.ordinal,
            offset,
            kind,
        }
    }

    /// A message that never has a body: the framing is `None` whatever the
    /// headers say, so conflicts are anomalies and nothing is an error.
    fn no_body(
        &self,
        cl_fields: &[&FramingField<'_>],
        te_fields: &[&FramingField<'_>],
    ) -> Result<FramingOutcome, ParseError> {
        let mut anomalies = Vec::new();
        let mut conflict: Option<u64> = None;

        // The head scanner leaves whitespace before the colon of a framing field
        // to this function. Here the framing is certain, so each such field is
        // one anomaly at its first whitespace byte, in received order and
        // before the anomalies that compare field values.
        for f in self.input.fields {
            if !(name_is(f, b"content-length") || name_is(f, b"transfer-encoding")) {
                continue;
            }
            let trimmed_len = f
                .field
                .name
                .iter()
                .rposition(|b| !is_ows(*b))
                .map_or(0, |p| p.saturating_add(1));
            if trimmed_len < f.field.name.len() {
                let at = f.name_offset.saturating_add(trimmed_len as u64);
                anomalies.push(self.anomaly(AnomalyKind::WhitespaceBeforeColon, at));
            }
        }

        if let (Some(first_cl), Some(first_te)) = (cl_fields.first(), te_fields.first()) {
            if ends_in_chunked(te_fields) {
                conflict = Some(first_cl.name_offset.max(first_te.name_offset));
            }
        }

        let mut first: Option<u64> = None;
        let mut repeated_reported = false;
        for f in cl_fields {
            let Some(value) = parse_content_length(&f.field.value) else {
                continue;
            };
            match first {
                None => first = Some(value),
                Some(expected) if expected != value => {
                    conflict = Some(conflict.map_or(f.name_offset, |c| c.min(f.name_offset)));
                }
                Some(_) => {
                    if !repeated_reported {
                        repeated_reported = true;
                        anomalies
                            .push(self.anomaly(AnomalyKind::RepeatedContentLength, f.value_offset));
                    }
                }
            }
        }

        if let Some(offset) = conflict {
            anomalies.push(self.anomaly(AnomalyKind::ConflictingFramingHeaders, offset));
        }
        Ok(FramingOutcome {
            framing: BodyFraming::None,
            anomalies,
        })
    }
}

/// A response to HEAD, a 1xx, a 204, a 304, or a 2xx to CONNECT.
fn response_never_has_body(input: &FramingInput<'_>) -> bool {
    let Some(status) = input.status else {
        return false;
    };
    input.request_method == MethodClass::Head
        || (100..200).contains(&status)
        || status == 204
        || status == 304
        || (input.request_method == MethodClass::Connect && (200..300).contains(&status))
}

/// Whether the field's trimmed name equals `lower` (lowercase), ignoring case
/// and any whitespace before the colon.
fn name_is(f: &FramingField<'_>, lower: &[u8]) -> bool {
    let name = f.field.name.as_ref();
    let end = name
        .iter()
        .rposition(|b| !is_ows(*b))
        .map_or(0, |p| p.saturating_add(1));
    name.get(..end)
        .is_some_and(|trimmed| trimmed.eq_ignore_ascii_case(lower))
}

/// Whether the last non-empty coding over all Transfer-Encoding fields is
/// exactly `chunked`, ignoring case.
fn ends_in_chunked(te_fields: &[&FramingField<'_>]) -> bool {
    let last = te_fields
        .iter()
        .flat_map(|f| f.field.value.split(|b| *b == b','))
        .map(trim_ows)
        .rfind(|token| !token.is_empty());
    last.is_some_and(|token| token.eq_ignore_ascii_case(b"chunked"))
}

fn trim_ows(mut bytes: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = bytes {
        if is_ows(*first) {
            bytes = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = bytes {
        if is_ows(*last) {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// Parse a Content-Length value: one or more ASCII digits that fit in `u64`.
/// The overflow check happens before each digit is added.
fn parse_content_length(value: &[u8]) -> Option<u64> {
    if value.is_empty() {
        return None;
    }
    let mut n: u64 = 0;
    for b in value {
        if !b.is_ascii_digit() {
            return None;
        }
        let digit = u64::from(b.wrapping_sub(b'0'));
        n = n.checked_mul(10)?.checked_add(digit)?;
    }
    Some(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    fn field(name: &'static str, value: &'static str) -> Field {
        Field {
            name: Bytes::from_static(name.as_bytes()),
            value: Bytes::from_static(value.as_bytes()),
        }
    }

    fn run(
        status: Option<u16>,
        method: MethodClass,
        version: Version,
        fields: &[Field],
    ) -> Result<FramingOutcome, ParseError> {
        // Offsets: field i has name offset 100 * (i + 1), value offset one more
        // than that plus the name length.
        let framing_fields: Vec<FramingField<'_>> = fields
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let base = 100u64 * (i as u64 + 1);
                FramingField {
                    field: f,
                    name_offset: base,
                    value_offset: base + f.name.len() as u64 + 2,
                }
            })
            .collect();
        let direction = if status.is_some() {
            Direction::ServerToClient
        } else {
            Direction::ClientToServer
        };
        choose_framing(&FramingInput {
            message: MessageRef {
                direction,
                ordinal: 0,
            },
            version,
            status,
            request_method: method,
            fields: &framing_fields,
        })
    }

    #[test]
    fn content_length_parsing_bounds() {
        assert_eq!(parse_content_length(b"0"), Some(0));
        assert_eq!(parse_content_length(b"007"), Some(7));
        assert_eq!(
            parse_content_length(b"18446744073709551615"),
            Some(u64::MAX)
        );
        assert_eq!(parse_content_length(b"18446744073709551616"), None);
        assert_eq!(parse_content_length(b""), None);
        assert_eq!(parse_content_length(b"+1"), None);
        assert_eq!(parse_content_length(b"1 "), None);
    }

    #[test]
    fn basic_choices() {
        let h11 = Version::Http11;
        let none = run(None, MethodClass::Other, h11, &[]).unwrap();
        assert_eq!(none.framing, BodyFraming::None);
        let until = run(Some(200), MethodClass::Other, h11, &[]).unwrap();
        assert_eq!(until.framing, BodyFraming::UntilClose);
        let cl = run(
            Some(200),
            MethodClass::Other,
            h11,
            &[field("Content-Length", "5")],
        )
        .unwrap();
        assert_eq!(cl.framing, BodyFraming::ContentLength(5));
        let chunked = run(
            None,
            MethodClass::Other,
            h11,
            &[field("transfer-ENCODING", "gzip, Chunked")],
        )
        .unwrap();
        assert_eq!(chunked.framing, BodyFraming::Chunked);
    }

    #[test]
    fn errors_report_offsets() {
        let h11 = Version::Http11;
        let both = run(
            None,
            MethodClass::Other,
            h11,
            &[
                field("Content-Length", "1"),
                field("Transfer-Encoding", "chunked"),
            ],
        )
        .unwrap_err();
        assert_eq!(both.kind, ErrorKind::ContentLengthWithChunked);
        assert_eq!(both.offset, 200);

        let conflict = run(
            Some(200),
            MethodClass::Other,
            h11,
            &[field("Content-Length", "1"), field("Content-Length", "2")],
        )
        .unwrap_err();
        assert_eq!(conflict.kind, ErrorKind::ConflictingContentLength);
        assert_eq!(conflict.offset, 200 + 14 + 2);

        let bad = run(
            None,
            MethodClass::Other,
            h11,
            &[field("Content-Length", "")],
        )
        .unwrap_err();
        assert_eq!(bad.kind, ErrorKind::InvalidContentLength);

        let te_req = run(
            None,
            MethodClass::Other,
            h11,
            &[field("Transfer-Encoding", "gzip")],
        )
        .unwrap_err();
        assert_eq!(te_req.kind, ErrorKind::UnsupportedTransferEncoding);

        let h10 = run(
            Some(200),
            MethodClass::Other,
            Version::Http10,
            &[field("Transfer-Encoding", "chunked")],
        )
        .unwrap_err();
        assert_eq!(h10.kind, ErrorKind::AmbiguousFramingField);
        assert_eq!(h10.offset, 100);

        let ws = run(
            None,
            MethodClass::Other,
            h11,
            &[field("Content-Length ", "1")],
        )
        .unwrap_err();
        assert_eq!(ws.kind, ErrorKind::AmbiguousFramingField);
    }

    #[test]
    fn no_body_messages_use_anomalies() {
        let h11 = Version::Http11;
        let head = run(
            Some(200),
            MethodClass::Head,
            h11,
            &[
                field("Content-Length", "1"),
                field("Transfer-Encoding", "chunked"),
            ],
        )
        .unwrap();
        assert_eq!(head.framing, BodyFraming::None);
        assert_eq!(head.anomalies.len(), 1);
        assert_eq!(
            head.anomalies.first().map(|a| (a.kind, a.offset)),
            Some((AnomalyKind::ConflictingFramingHeaders, 200))
        );

        let no_content = run(
            Some(204),
            MethodClass::Other,
            h11,
            &[field("Content-Length", "1"), field("Content-Length", "2")],
        )
        .unwrap();
        assert_eq!(no_content.framing, BodyFraming::None);
        assert_eq!(
            no_content.anomalies.first().map(|a| a.kind),
            Some(AnomalyKind::ConflictingFramingHeaders)
        );

        let connect = run(Some(200), MethodClass::Connect, h11, &[]).unwrap();
        assert_eq!(connect.framing, BodyFraming::None);
        let connect_err = run(Some(502), MethodClass::Connect, h11, &[]).unwrap();
        assert_eq!(connect_err.framing, BodyFraming::UntilClose);
    }

    #[test]
    fn no_body_whitespace_before_colon_is_one_anomaly_per_framing_field() {
        let h11 = Version::Http11;
        // The first whitespace byte follows the 14-byte name at offset 100.
        let cl = run(
            Some(204),
            MethodClass::Other,
            h11,
            &[field("Content-Length ", "1")],
        )
        .unwrap();
        assert_eq!(cl.framing, BodyFraming::None);
        assert_eq!(
            cl.anomalies
                .iter()
                .map(|a| (a.kind, a.offset))
                .collect::<Vec<_>>(),
            vec![(AnomalyKind::WhitespaceBeforeColon, 114)]
        );

        // Transfer-Encoding with a tab and a space: the anomaly is at the tab,
        // and it comes before the anomaly that compares values.
        let te = run(
            Some(304),
            MethodClass::Other,
            h11,
            &[
                field("Content-Length", "1"),
                field("Transfer-Encoding\t ", "chunked"),
            ],
        )
        .unwrap();
        assert_eq!(
            te.anomalies
                .iter()
                .map(|a| (a.kind, a.offset))
                .collect::<Vec<_>>(),
            vec![
                (AnomalyKind::WhitespaceBeforeColon, 217),
                (AnomalyKind::ConflictingFramingHeaders, 200),
            ]
        );

        // A response to HEAD and a 2xx to CONNECT behave the same way.
        let head = run(
            Some(200),
            MethodClass::Head,
            h11,
            &[field("Transfer-Encoding ", "chunked")],
        )
        .unwrap();
        assert_eq!(head.anomalies.len(), 1);
        let connect = run(
            Some(200),
            MethodClass::Connect,
            h11,
            &[field("Content-Length ", "1")],
        )
        .unwrap();
        assert_eq!(connect.anomalies.len(), 1);
    }

    #[test]
    fn body_bearing_whitespace_before_colon_is_only_the_error() {
        let err = run(
            Some(200),
            MethodClass::Other,
            Version::Http11,
            &[field("Transfer-Encoding ", "chunked")],
        )
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::AmbiguousFramingField);
        assert_eq!(err.offset, 100);
    }

    /// Expected result of one table row: the framing and `(kind, offset)` of
    /// each anomaly, or the error kind and offset.
    type Expected = Result<(BodyFraming, Vec<(AnomalyKind, u64)>), (ErrorKind, u64)>;

    const CL: &str = "Content-Length";
    const TE: &str = "Transfer-Encoding";
    // `run` puts field i's name at 100 * (i + 1) and its value at the name plus
    // the name length plus 2, so Content-Length values sit 16 bytes after the
    // name and Transfer-Encoding values 19.

    fn row(
        label: &str,
        status: Option<u16>,
        method: MethodClass,
        version: Version,
        pairs: &[(&'static str, &'static str)],
        expected: Expected,
    ) {
        let fields: Vec<Field> = pairs.iter().map(|(n, v)| field(n, v)).collect();
        let actual = run(status, method, version, &fields)
            .map(|o| {
                (
                    o.framing,
                    o.anomalies.iter().map(|a| (a.kind, a.offset)).collect(),
                )
            })
            .map_err(|e| (e.kind, e.offset));
        assert_eq!(actual, expected, "row: {label}");
    }

    #[test]
    fn framing_table_no_body_responses() {
        let (h11, other) = (Version::Http11, MethodClass::Other);
        let ok_none = || Ok((BodyFraming::None, vec![]));
        row(
            "HEAD 200 with CL",
            Some(200),
            MethodClass::Head,
            h11,
            &[(CL, "5")],
            ok_none(),
        );
        row(
            "HEAD 200 chunked",
            Some(200),
            MethodClass::Head,
            h11,
            &[(TE, "chunked")],
            ok_none(),
        );
        row("100", Some(100), other, h11, &[], ok_none());
        row("101", Some(101), other, h11, &[], ok_none());
        row("199", Some(199), other, h11, &[(CL, "9")], ok_none());
        row(
            "204 with CL",
            Some(204),
            other,
            h11,
            &[(CL, "5")],
            ok_none(),
        );
        row(
            "304 with CL",
            Some(304),
            other,
            h11,
            &[(CL, "5")],
            ok_none(),
        );
        row(
            "CONNECT 200",
            Some(200),
            MethodClass::Connect,
            h11,
            &[],
            ok_none(),
        );
        row(
            "CONNECT 299",
            Some(299),
            MethodClass::Connect,
            h11,
            &[],
            ok_none(),
        );
        row(
            "HTTP/1.0 HEAD",
            Some(200),
            MethodClass::Head,
            Version::Http10,
            &[(TE, "chunked")],
            ok_none(),
        );
        // A framing-field name with whitespace is one anomaly, not an error, when
        // no body can follow. The name is at 100 and is 14 bytes long.
        row(
            "204 whitespace name",
            Some(204),
            other,
            h11,
            &[("Content-Length ", "1")],
            Ok((
                BodyFraming::None,
                vec![(AnomalyKind::WhitespaceBeforeColon, 114)],
            )),
        );
        row(
            "HEAD CL conflict",
            Some(200),
            MethodClass::Head,
            h11,
            &[(CL, "1"), (CL, "2")],
            Ok((
                BodyFraming::None,
                vec![(AnomalyKind::ConflictingFramingHeaders, 200)],
            )),
        );
        row(
            "204 CL then chunked",
            Some(204),
            other,
            h11,
            &[(CL, "1"), (TE, "chunked")],
            Ok((
                BodyFraming::None,
                vec![(AnomalyKind::ConflictingFramingHeaders, 200)],
            )),
        );
        row(
            "304 chunked then CL",
            Some(304),
            other,
            h11,
            &[(TE, "chunked"), (CL, "1")],
            Ok((
                BodyFraming::None,
                vec![(AnomalyKind::ConflictingFramingHeaders, 200)],
            )),
        );
        row(
            "HEAD repeated CL",
            Some(200),
            MethodClass::Head,
            h11,
            &[(CL, "4"), (CL, "4")],
            Ok((
                BodyFraming::None,
                vec![(AnomalyKind::RepeatedContentLength, 216)],
            )),
        );
    }

    #[test]
    fn framing_table_body_bearing_messages() {
        let (h11, h10, other) = (Version::Http11, Version::Http10, MethodClass::Other);
        let cl = |n| Ok((BodyFraming::ContentLength(n), vec![]));
        row(
            "request no headers",
            None,
            other,
            h11,
            &[],
            Ok((BodyFraming::None, vec![])),
        );
        row(
            "request no headers 1.0",
            None,
            other,
            h10,
            &[],
            Ok((BodyFraming::None, vec![])),
        );
        row(
            "response no headers",
            Some(200),
            other,
            h11,
            &[],
            Ok((BodyFraming::UntilClose, vec![])),
        );
        row(
            "response no headers 1.0",
            Some(200),
            other,
            h10,
            &[],
            Ok((BodyFraming::UntilClose, vec![])),
        );
        row(
            "205 no headers",
            Some(205),
            other,
            h11,
            &[],
            Ok((BodyFraming::UntilClose, vec![])),
        );
        row(
            "CONNECT 407",
            Some(407),
            MethodClass::Connect,
            h11,
            &[],
            Ok((BodyFraming::UntilClose, vec![])),
        );
        row("request CL 1.0", None, other, h10, &[(CL, "3")], cl(3));
        row(
            "response CL 1.0",
            Some(200),
            other,
            h10,
            &[(CL, "0")],
            cl(0),
        );
        row(
            "request HEAD method ignored",
            None,
            MethodClass::Head,
            h11,
            &[(CL, "4")],
            cl(4),
        );
        row(
            "CL u64::MAX",
            Some(200),
            other,
            h11,
            &[(CL, "18446744073709551615")],
            cl(u64::MAX),
        );
        row(
            "CL leading zeros",
            Some(200),
            other,
            h11,
            &[(CL, "007")],
            cl(7),
        );
        row(
            "CL overflow",
            None,
            other,
            h11,
            &[(CL, "18446744073709551616")],
            Err((ErrorKind::InvalidContentLength, 116)),
        );
        row(
            "CL empty",
            None,
            other,
            h11,
            &[(CL, "")],
            Err((ErrorKind::InvalidContentLength, 116)),
        );
        row(
            "CL plus sign",
            None,
            other,
            h11,
            &[(CL, "+1")],
            Err((ErrorKind::InvalidContentLength, 116)),
        );
        row(
            "CL list",
            None,
            other,
            h11,
            &[(CL, "1, 1")],
            Err((ErrorKind::InvalidContentLength, 116)),
        );
        row(
            "CL second invalid",
            None,
            other,
            h11,
            &[(CL, "1"), (CL, "x")],
            Err((ErrorKind::InvalidContentLength, 216)),
        );
        row(
            "CL conflict",
            Some(200),
            other,
            h11,
            &[(CL, "1"), (CL, "2")],
            Err((ErrorKind::ConflictingContentLength, 216)),
        );
        row(
            "CL repeated three times",
            None,
            other,
            h11,
            &[(CL, "3"), (CL, "3"), (CL, "3")],
            Ok((
                BodyFraming::ContentLength(3),
                vec![(AnomalyKind::RepeatedContentLength, 216)],
            )),
        );
        row(
            "TE chunked",
            None,
            other,
            h11,
            &[(TE, "chunked")],
            Ok((BodyFraming::Chunked, vec![])),
        );
        row(
            "TE chunked response",
            Some(200),
            other,
            h11,
            &[(TE, "CHUNKED")],
            Ok((BodyFraming::Chunked, vec![])),
        );
        row(
            "TE gzip, chunked",
            None,
            other,
            h11,
            &[(TE, "gzip, chunked")],
            Ok((BodyFraming::Chunked, vec![])),
        );
        row(
            "TE across fields",
            None,
            other,
            h11,
            &[(TE, "gzip"), (TE, "chunked")],
            Ok((BodyFraming::Chunked, vec![])),
        );
        row(
            "TE chunked then CL",
            None,
            other,
            h11,
            &[(TE, "chunked"), (CL, "1")],
            Err((ErrorKind::ContentLengthWithChunked, 200)),
        );
        row(
            "CL then TE chunked response",
            Some(200),
            other,
            h11,
            &[(CL, "1"), (TE, "chunked")],
            Err((ErrorKind::ContentLengthWithChunked, 200)),
        );
        row(
            "request TE not chunked",
            None,
            other,
            h11,
            &[(TE, "gzip")],
            Err((ErrorKind::UnsupportedTransferEncoding, 119)),
        );
        row(
            "request TE chunked not last",
            None,
            other,
            h11,
            &[(TE, "chunked, gzip")],
            Err((ErrorKind::UnsupportedTransferEncoding, 119)),
        );
        row(
            "response TE not chunked",
            Some(200),
            other,
            h11,
            &[(TE, "gzip")],
            Ok((BodyFraming::UntilClose, vec![])),
        );
        row(
            "response TE not chunked with CL",
            Some(200),
            other,
            h11,
            &[(CL, "3"), (TE, "gzip")],
            Ok((
                BodyFraming::UntilClose,
                vec![(AnomalyKind::ContentLengthIgnored, 100)],
            )),
        );
        row(
            "request 1.0 TE chunked",
            None,
            other,
            h10,
            &[(TE, "chunked")],
            Err((ErrorKind::AmbiguousFramingField, 100)),
        );
        row(
            "response 1.0 TE chunked with CL",
            Some(200),
            other,
            h10,
            &[(CL, "1"), (TE, "chunked")],
            Err((ErrorKind::AmbiguousFramingField, 200)),
        );
        row(
            "whitespace before colon CL",
            None,
            other,
            h11,
            &[("Content-Length ", "1")],
            Err((ErrorKind::AmbiguousFramingField, 100)),
        );
        row(
            "whitespace before colon TE",
            Some(200),
            other,
            h11,
            &[("Transfer-Encoding\t", "chunked")],
            Err((ErrorKind::AmbiguousFramingField, 100)),
        );
    }

    #[test]
    fn repeated_and_ignored_anomalies() {
        let h11 = Version::Http11;
        let rep = run(
            None,
            MethodClass::Other,
            h11,
            &[field("Content-Length", "3"), field("content-length", "3")],
        )
        .unwrap();
        assert_eq!(rep.framing, BodyFraming::ContentLength(3));
        assert_eq!(
            rep.anomalies.first().map(|a| (a.kind, a.offset)),
            Some((AnomalyKind::RepeatedContentLength, 200 + 14 + 2))
        );

        let ign = run(
            Some(200),
            MethodClass::Other,
            h11,
            &[
                field("Transfer-Encoding", "gzip"),
                field("Content-Length", "3"),
            ],
        )
        .unwrap();
        assert_eq!(ign.framing, BodyFraming::UntilClose);
        assert_eq!(
            ign.anomalies.first().map(|a| (a.kind, a.offset)),
            Some((AnomalyKind::ContentLengthIgnored, 200))
        );
    }
}
