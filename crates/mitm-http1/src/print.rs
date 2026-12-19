//! print_head, print_chunk, and print_trailer, used by the round-trip property.
//!
//! The printer renders structure in canonical RFC 9112 form: CRLF line endings,
//! no obsolete line folding, no whitespace before the colon, and fields in the
//! order they were received. It does not reproduce the original bytes.

use bytes::{BufMut, Bytes, BytesMut};

use crate::event::{Field, RequestHead, ResponseHead, Version};

/// A head to render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadView<'a> {
    Request(&'a RequestHead),
    Response(&'a ResponseHead),
}

const CRLF: &[u8] = b"\r\n";

fn version_bytes(version: Version) -> &'static [u8] {
    match version {
        Version::Http10 => b"HTTP/1.0",
        Version::Http11 => b"HTTP/1.1",
    }
}

fn is_ows(byte: u8) -> bool {
    byte == b' ' || byte == b'\t'
}

fn is_line_break(byte: u8) -> bool {
    byte == b'\r' || byte == b'\n'
}

/// Writes a field value with every folded line break (a line ending followed by
/// optional whitespace) replaced by one SP, so the output has no folding.
fn put_unfolded(out: &mut BytesMut, value: &[u8]) {
    let mut iter = value.iter().copied().peekable();
    while let Some(byte) = iter.next() {
        if !is_line_break(byte) {
            out.put_u8(byte);
            continue;
        }
        // Consume the whole line ending, then the whitespace that continued the line.
        if byte == b'\r' && iter.peek() == Some(&b'\n') {
            iter.next();
        }
        while iter.peek().copied().is_some_and(is_ows) {
            iter.next();
        }
        out.put_u8(b' ');
    }
}

fn put_fields(out: &mut BytesMut, fields: &[Field]) {
    for field in fields {
        let name_len = field
            .name
            .iter()
            .rposition(|byte| !is_ows(*byte))
            .map_or(0, |index| index.saturating_add(1));
        out.put_slice(field.name.get(..name_len).unwrap_or(&field.name));
        out.put_u8(b':');
        if !field.value.is_empty() {
            out.put_u8(b' ');
            put_unfolded(out, &field.value);
        }
        out.put_slice(CRLF);
    }
}

/// Renders a RequestHead or ResponseHead and its fields back to the bytes RFC 9112
/// would accept, using CRLF line endings and no obsolete folding, regardless of the
/// anomalies the original wire bytes carried.
pub fn print_head(head: &HeadView<'_>) -> Bytes {
    let mut out = BytesMut::new();
    match head {
        HeadView::Request(request) => {
            out.put_slice(&request.method);
            out.put_u8(b' ');
            out.put_slice(&request.target);
            out.put_u8(b' ');
            out.put_slice(version_bytes(request.version));
            out.put_slice(CRLF);
            put_fields(&mut out, &request.fields);
        }
        HeadView::Response(response) => {
            out.put_slice(version_bytes(response.version));
            out.put_u8(b' ');
            out.put_slice(format!("{:03}", response.status).as_bytes());
            out.put_u8(b' ');
            out.put_slice(&response.reason);
            out.put_slice(CRLF);
            put_fields(&mut out, &response.fields);
        }
    }
    out.put_slice(CRLF);
    out.freeze()
}

/// Renders one chunk: the size in lowercase hex, CRLF, the data, CRLF.
pub fn print_chunk(data: &[u8]) -> Bytes {
    let mut out = BytesMut::with_capacity(data.len().saturating_add(20));
    out.put_slice(format!("{:x}", data.len()).as_bytes());
    out.put_slice(CRLF);
    out.put_slice(data);
    out.put_slice(CRLF);
    out.freeze()
}

/// Renders the last chunk and its Trailer fields: "0\r\n", each field, "\r\n".
pub fn print_trailer(trailers: &[Field]) -> Bytes {
    let mut out = BytesMut::new();
    out.put_slice(b"0\r\n");
    put_fields(&mut out, trailers);
    out.put_slice(CRLF);
    out.freeze()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(name: &'static [u8], value: &'static [u8]) -> Field {
        Field {
            name: Bytes::from_static(name),
            value: Bytes::from_static(value),
        }
    }

    fn request(version: Version, fields: Vec<Field>) -> RequestHead {
        RequestHead {
            ordinal: 0,
            offset: 0,
            raw: Bytes::new(),
            method: Bytes::from_static(b"GET"),
            target: Bytes::from_static(b"/index.html"),
            version,
            fields,
        }
    }

    fn response(status: u16, reason: &'static [u8], fields: Vec<Field>) -> ResponseHead {
        ResponseHead {
            ordinal: 0,
            offset: 0,
            raw: Bytes::new(),
            version: Version::Http11,
            status,
            reason: Bytes::from_static(reason),
            fields,
        }
    }

    #[test]
    fn prints_request_head_in_received_order() {
        let head = request(
            Version::Http11,
            vec![field(b"Host", b"example.com"), field(b"Accept", b"*/*")],
        );
        let printed = print_head(&HeadView::Request(&head));
        assert_eq!(
            &printed[..],
            &b"GET /index.html HTTP/1.1\r\nHost: example.com\r\nAccept: */*\r\n\r\n"[..]
        );
    }

    #[test]
    fn prints_request_head_without_fields_and_http10() {
        let head = request(Version::Http10, Vec::new());
        let printed = print_head(&HeadView::Request(&head));
        assert_eq!(&printed[..], &b"GET /index.html HTTP/1.0\r\n\r\n"[..]);
    }

    #[test]
    fn prints_response_head_with_zero_padded_status() {
        let head = response(200, b"OK", vec![field(b"Content-Length", b"0")]);
        let printed = print_head(&HeadView::Response(&head));
        assert_eq!(
            &printed[..],
            &b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"[..]
        );

        let low = response(99, b"Odd", Vec::new());
        let printed = print_head(&HeadView::Response(&low));
        assert_eq!(&printed[..], &b"HTTP/1.1 099 Odd\r\n\r\n"[..]);
    }

    #[test]
    fn prints_response_with_empty_reason_keeping_the_separator() {
        let head = response(204, b"", Vec::new());
        let printed = print_head(&HeadView::Response(&head));
        assert_eq!(&printed[..], &b"HTTP/1.1 204 \r\n\r\n"[..]);
    }

    #[test]
    fn unfolds_obsolete_line_folding_and_drops_name_whitespace() {
        let head = request(
            Version::Http11,
            vec![
                field(b"X-Fold", b"one\r\n  two\n\tthree"),
                field(b"Spaced \t", b"v"),
            ],
        );
        let printed = print_head(&HeadView::Request(&head));
        assert_eq!(
            &printed[..],
            &b"GET /index.html HTTP/1.1\r\nX-Fold: one two three\r\nSpaced: v\r\n\r\n"[..]
        );
    }

    #[test]
    fn prints_empty_field_value_without_trailing_space() {
        let head = request(Version::Http11, vec![field(b"X-Empty", b"")]);
        let printed = print_head(&HeadView::Request(&head));
        assert_eq!(
            &printed[..],
            &b"GET /index.html HTTP/1.1\r\nX-Empty:\r\n\r\n"[..]
        );
    }

    #[test]
    fn prints_chunk_with_lowercase_hex_size() {
        assert_eq!(&print_chunk(b"hello")[..], &b"5\r\nhello\r\n"[..]);
        let data = [b'a'; 26];
        let printed = print_chunk(&data);
        assert!(printed.starts_with(b"1a\r\n"));
        assert!(printed.ends_with(b"\r\n"));
        assert_eq!(printed.len(), 4 + 26 + 2);
    }

    #[test]
    fn prints_empty_chunk_as_last_chunk_form() {
        assert_eq!(&print_chunk(b"")[..], &b"0\r\n\r\n"[..]);
    }

    #[test]
    fn prints_trailer_block() {
        let trailers = vec![field(b"Expires", b"never"), field(b"X-Sum", b"abc")];
        assert_eq!(
            &print_trailer(&trailers)[..],
            &b"0\r\nExpires: never\r\nX-Sum: abc\r\n\r\n"[..]
        );
    }

    #[test]
    fn prints_trailer_without_fields() {
        assert_eq!(&print_trailer(&[])[..], &b"0\r\n\r\n"[..]);
    }
}
