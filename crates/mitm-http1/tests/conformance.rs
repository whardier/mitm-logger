//! Conformance vectors: the message examples and the chunked coding of RFC 9112.
//!
//! Each vector is a file in `tests/vectors/`, written by hand from the RFC text (see
//! `tests/vectors/README.md`). The expected events are written out here by hand too, so
//! the oracle lives inside the Workspace and is not a third-party HTTP library. Every
//! vector is replayed three ways (whole, one byte at a time, and server direction first)
//! and must give the same events each time.
//!
//! **Validates: Requirements 2.1, 2.2, 2.4**

mod support;

use std::path::PathBuf;

use bytes::Bytes;
use mitm_http1::{
    Anomaly, AnomalyKind, BodyData, BodyEnd, BodyFraming, BodyStart, Direction, Event, Field,
    IncompleteBody, MessageRef, RequestHead, ResponseHead, Tunnel, Upgrade, Version,
};
use support::{C2S, Step, canonical_by_direction, run_steps, whole_steps};

// ---------------------------------------------------------------------------
// Vector loading and replay
// ---------------------------------------------------------------------------

/// Reads a vector. `.http` files get each LF sent as CRLF; `.raw` files are sent as stored.
fn vector(name: &str) -> Vec<u8> {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "vectors", name]
        .iter()
        .collect();
    let data = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    if name.ends_with(".raw") {
        return data;
    }
    assert!(
        !data.contains(&b'\r'),
        "{name}: a .http vector holds LF only"
    );
    let mut out = Vec::with_capacity(data.len() + data.len() / 20);
    for byte in data {
        if byte == b'\n' {
            out.push(b'\r');
        }
        out.push(byte);
    }
    out
}

/// The request used to pair a response vector that has no request of its own.
const GET_REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: www.example.org\r\n\r\n";

struct Played {
    client: Vec<Event>,
    server: Vec<Event>,
}

/// Replays a request stream and a response stream three ways, asserts the three agree,
/// and returns the events of each direction. `end_server` calls `end` for the server
/// direction too, which is what a read-until-close body needs to finish.
fn play(client: &[u8], server: &[u8], end_server: bool) -> Played {
    let ends: &[Direction] = if end_server {
        &[Direction::ServerToClient]
    } else {
        &[]
    };

    let whole = run_steps(&whole_steps(client, server, false), ends);
    let reference = canonical_by_direction(&whole.events);

    let server_first = run_steps(&whole_steps(client, server, true), ends);
    assert_eq!(
        canonical_by_direction(&server_first.events),
        reference,
        "server-first order changed the events"
    );

    let mut bytewise = Vec::new();
    for byte in client {
        bytewise.push(Step {
            direction: C2S,
            data: vec![*byte],
        });
    }
    for byte in server {
        bytewise.push(Step {
            direction: Direction::ServerToClient,
            data: vec![*byte],
        });
    }
    let split = run_steps(&bytewise, ends);
    assert_eq!(
        canonical_by_direction(&split.events),
        reference,
        "one-byte pushes changed the events"
    );

    Played {
        client: reference.0,
        server: reference.1,
    }
}

// ---------------------------------------------------------------------------
// Expected-event constructors
// ---------------------------------------------------------------------------

fn b(text: &str) -> Bytes {
    Bytes::copy_from_slice(text.as_bytes())
}

fn field(name: &str, value: &str) -> Field {
    Field {
        name: b(name),
        value: b(value),
    }
}

fn req_ref(ordinal: u64) -> MessageRef {
    MessageRef {
        direction: Direction::ClientToServer,
        ordinal,
    }
}

fn res_ref(ordinal: u64) -> MessageRef {
    MessageRef {
        direction: Direction::ServerToClient,
        ordinal,
    }
}

/// A request head whose `raw` is the first `raw_len` bytes of `wire`.
#[allow(clippy::too_many_arguments)]
fn request_head(
    wire: &[u8],
    raw_len: usize,
    ordinal: u64,
    offset: u64,
    method: &str,
    target: &str,
    version: Version,
    fields: Vec<Field>,
) -> Event {
    Event::RequestHead(RequestHead {
        ordinal,
        offset,
        raw: Bytes::copy_from_slice(&wire[..raw_len]),
        method: b(method),
        target: b(target),
        version,
        fields,
    })
}

fn response_head(
    wire: &[u8],
    ordinal: u64,
    version: Version,
    status: u16,
    reason: &str,
    fields: Vec<Field>,
) -> ResponseHead {
    let head_len = head_length(wire);
    ResponseHead {
        ordinal,
        offset: 0,
        raw: Bytes::copy_from_slice(&wire[..head_len]),
        version,
        status,
        reason: b(reason),
        fields,
    }
}

/// Length of the head at the start of `wire`, through the first blank line (CRLF CRLF).
fn head_length(wire: &[u8]) -> usize {
    wire.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 4)
        .expect("vector has a blank line")
}

fn bare_lf(offset: u64) -> Event {
    Event::Anomaly(Anomaly {
        direction: Direction::ClientToServer,
        ordinal: 0,
        offset,
        kind: AnomalyKind::BareLineFeed,
    })
}

fn fold_anomaly(offset: u64) -> Event {
    Event::Anomaly(Anomaly {
        direction: Direction::ClientToServer,
        ordinal: 0,
        offset,
        kind: AnomalyKind::ObsoleteLineFolding,
    })
}

fn start(message: MessageRef, framing: BodyFraming) -> Event {
    Event::BodyStart(BodyStart { message, framing })
}

fn data(message: MessageRef, text: &str) -> Event {
    Event::BodyData(BodyData {
        message,
        data: b(text),
    })
}

fn end(message: MessageRef) -> Event {
    Event::BodyEnd(BodyEnd {
        message,
        trailers: Vec::new(),
    })
}

fn end_with(message: MessageRef, trailers: Vec<Field>) -> Event {
    Event::BodyEnd(BodyEnd { message, trailers })
}

/// Expected events of a request with no body.
fn bodyless_request(
    wire: &[u8],
    method: &str,
    target: &str,
    version: Version,
    fields: Vec<Field>,
) -> Vec<Event> {
    vec![
        request_head(
            wire,
            head_length(wire),
            0,
            0,
            method,
            target,
            version,
            fields,
        ),
        start(req_ref(0), BodyFraming::None),
        end(req_ref(0)),
    ]
}

// ---------------------------------------------------------------------------
// Request examples (RFC 9112 sections 2.2, 3.2, 3.3, 5.2)
// ---------------------------------------------------------------------------

/// Section 3.2.1: "GET /where?q=now HTTP/1.1" with "Host: www.example.org".
#[test]
fn origin_form_request_of_section_3_2_1() {
    let wire = vector("req-3.2.1-origin-form.http");
    let played = play(&wire, b"", false);
    assert_eq!(
        played.client,
        bodyless_request(
            &wire,
            "GET",
            "/where?q=now",
            Version::Http11,
            vec![field("Host", "www.example.org")],
        )
    );
    assert!(played.server.is_empty());
}

/// Section 3.2.2: the absolute-form request target is kept whole.
#[test]
fn absolute_form_request_of_section_3_2_2() {
    let wire = vector("req-3.2.2-absolute-form.http");
    let played = play(&wire, b"", false);
    assert_eq!(
        played.client,
        bodyless_request(
            &wire,
            "GET",
            "http://www.example.org/pub/WWW/TheProject.html",
            Version::Http11,
            vec![field("Host", "www.example.org")],
        )
    );
}

/// Section 3.2.4: the asterisk-form target of a server-wide OPTIONS request.
#[test]
fn asterisk_form_request_of_section_3_2_4() {
    let wire = vector("req-3.2.4-options-asterisk.http");
    let played = play(&wire, b"", false);
    assert_eq!(
        played.client,
        bodyless_request(
            &wire,
            "OPTIONS",
            "*",
            Version::Http11,
            vec![field("Host", "www.example.org:8001")],
        )
    );
}

/// Section 3.3, example 1 and example 2.
#[test]
fn target_uri_examples_of_section_3_3() {
    let wire = vector("req-3.3-example-1.http");
    assert_eq!(
        play(&wire, b"", false).client,
        bodyless_request(
            &wire,
            "GET",
            "/pub/WWW/TheProject.html",
            Version::Http11,
            vec![field("Host", "www.example.org")],
        )
    );

    let wire = vector("req-3.3-example-2.http");
    assert_eq!(
        play(&wire, b"", false).client,
        bodyless_request(
            &wire,
            "OPTIONS",
            "*",
            Version::Http11,
            vec![field("Host", "www.example.org:8080")],
        )
    );
}

/// Section 2.2: a recipient MAY take a single LF as a line terminator. The head is kept
/// as received, with one anomaly per bare LF: the request line (offset 25), the Host line
/// (offset 47), and the blank line (offset 48).
#[test]
fn bare_lf_request_of_section_2_2() {
    let wire = vector("req-2.2-bare-lf.raw");
    let played = play(&wire, b"", false);
    let head_len = wire.len();
    assert_eq!(
        played.client,
        vec![
            bare_lf(25),
            bare_lf(47),
            bare_lf(48),
            request_head(
                &wire,
                head_len,
                0,
                0,
                "GET",
                "/where?q=now",
                Version::Http11,
                vec![field("Host", "www.example.org")],
            ),
            start(req_ref(0), BodyFraming::None),
            end(req_ref(0)),
        ]
    );
}

/// Section 5.2: an obs-fold continuation is joined to the value with one SP per fold,
/// and the line breaks stay in `raw`.
#[test]
fn obsolete_line_folding_of_section_5_2() {
    let wire = vector("req-5.2-obs-fold.http");
    let played = play(&wire, b"", false);
    // The anomaly names the first byte of the continuation's whitespace: the SP after
    // "X-Folded: first\r\n" (offset 60) and the HTAB after "   second\r\n" (offset 71).
    assert_eq!(&wire[60..63], b"   ");
    assert_eq!(wire[71], b'\t');
    let head_len = head_length(&wire);
    assert_eq!(
        played.client,
        vec![
            fold_anomaly(60),
            fold_anomaly(71),
            request_head(
                &wire,
                head_len,
                0,
                0,
                "GET",
                "/fold",
                Version::Http11,
                vec![
                    field("Host", "www.example.org"),
                    field("X-Folded", "first second third"),
                    field("Accept", "*/*"),
                ],
            ),
            start(req_ref(0), BodyFraming::None),
            end(req_ref(0)),
        ]
    );
}

/// Section 6.2: a Content-Length request body.
#[test]
fn content_length_request_body() {
    let wire = vector("req-6.2-content-length.http");
    let played = play(&wire, b"", false);
    let head_len = head_length(&wire);
    assert_eq!(
        played.client,
        vec![
            request_head(
                &wire,
                head_len,
                0,
                0,
                "POST",
                "/submit",
                Version::Http11,
                vec![
                    field("Host", "www.example.org"),
                    field("Content-Length", "11"),
                ],
            ),
            start(req_ref(0), BodyFraming::ContentLength(11)),
            data(req_ref(0), "hello world"),
            end(req_ref(0)),
        ]
    );
}

// ---------------------------------------------------------------------------
// Status lines and response framing (RFC 9112 sections 4 and 6)
// ---------------------------------------------------------------------------

/// Section 4: status-line = HTTP-version SP status-code SP [ reason-phrase ].
#[test]
fn status_line_of_section_4() {
    let wire = vector("res-4-status-line.http");
    let played = play(GET_REQUEST, &wire, false);
    assert_eq!(
        played.server,
        vec![
            Event::ResponseHead(response_head(
                &wire,
                0,
                Version::Http11,
                200,
                "OK",
                vec![field("Content-Length", "0")],
            )),
            start(res_ref(0), BodyFraming::ContentLength(0)),
            end(res_ref(0)),
        ]
    );
}

/// Section 4: the reason phrase is optional, so "HTTP/1.1 404 " has an empty reason and
/// is not an anomaly.
#[test]
fn empty_reason_phrase_of_section_4() {
    let wire = vector("res-4-empty-reason.http");
    let played = play(GET_REQUEST, &wire, false);
    assert_eq!(
        played.server,
        vec![
            Event::ResponseHead(response_head(
                &wire,
                0,
                Version::Http11,
                404,
                "",
                vec![field("Content-Length", "0")],
            )),
            start(res_ref(0), BodyFraming::ContentLength(0)),
            end(res_ref(0)),
        ]
    );
}

/// Section 6.2: a Content-Length response body, with the reason phrase and fields as sent.
#[test]
fn content_length_response_of_section_6_2() {
    let wire = vector("res-6.2-content-length.http");
    let played = play(GET_REQUEST, &wire, false);
    assert_eq!(
        played.server,
        vec![
            Event::ResponseHead(response_head(
                &wire,
                0,
                Version::Http11,
                200,
                "OK",
                vec![
                    field("Content-Type", "text/plain"),
                    field("Content-Length", "11"),
                ],
            )),
            start(res_ref(0), BodyFraming::ContentLength(11)),
            data(res_ref(0), "hello world"),
            end(res_ref(0)),
        ]
    );
}

/// Section 6.3 rule 8: an HTTP/1.0 response without length ends when the server closes.
#[test]
fn http10_response_ends_at_close_of_section_6_3() {
    let wire = vector("res-6.3-http10-until-close.http");

    let finished = play(GET_REQUEST, &wire, true);
    assert_eq!(
        finished.server,
        vec![
            Event::ResponseHead(response_head(
                &wire,
                0,
                Version::Http10,
                200,
                "OK",
                vec![field("Content-Type", "text/plain")],
            )),
            start(res_ref(0), BodyFraming::UntilClose),
            data(res_ref(0), "until close"),
            end(res_ref(0)),
        ]
    );

    // Without the close the body is still open, and nothing says it ended.
    let open = play(GET_REQUEST, &wire, false);
    assert!(
        !open
            .server
            .iter()
            .any(|e| matches!(e, Event::BodyEnd(_) | Event::IncompleteBody(_))),
        "a read-until-close body ended before the connection closed: {:?}",
        open.server
    );
}

/// Section 6.3 rule 1: a 204 response has no body, whatever its fields claim.
#[test]
fn no_content_response_has_no_body_of_section_6_3() {
    let wire = vector("res-6.3-204.http");
    let played = play(GET_REQUEST, &wire, false);
    let head = response_head(
        &wire,
        0,
        Version::Http11,
        204,
        "No Content",
        vec![field("Content-Length", "5")],
    );
    let kinds: Vec<&Event> = played
        .server
        .iter()
        .filter(|e| !matches!(e, Event::Anomaly(_)))
        .collect();
    assert_eq!(
        kinds,
        vec![
            &Event::ResponseHead(head),
            &start(res_ref(0), BodyFraming::None),
            &end(res_ref(0)),
        ]
    );
}

/// Section 6.3 rule 1: a 304 response has no body.
#[test]
fn not_modified_response_has_no_body_of_section_6_3() {
    let wire = vector("res-6.3-304.http");
    let played = play(GET_REQUEST, &wire, false);
    assert_eq!(
        played.server,
        vec![
            Event::ResponseHead(response_head(
                &wire,
                0,
                Version::Http11,
                304,
                "Not Modified",
                vec![field("ETag", "\"xyzzy\"")],
            )),
            start(res_ref(0), BodyFraming::None),
            end(res_ref(0)),
        ]
    );
}

/// Section 6.3 rule 1: a response to HEAD has no body even with a Content-Length.
#[test]
fn head_response_has_no_body_of_section_6_3() {
    let request = b"HEAD /where?q=now HTTP/1.1\r\nHost: www.example.org\r\n\r\n";
    let wire = vector("res-6.3-head.http");
    let played = play(request, &wire, false);
    assert_eq!(
        played.server,
        vec![
            Event::ResponseHead(response_head(
                &wire,
                0,
                Version::Http11,
                200,
                "OK",
                vec![field("Content-Length", "11")],
            )),
            start(res_ref(0), BodyFraming::None),
            end(res_ref(0)),
        ]
    );
}

// ---------------------------------------------------------------------------
// Chunked coding (RFC 9112 section 7.1)
// ---------------------------------------------------------------------------

/// Sections 7.1 and 7.1.3: chunk-size is hexadecimal, the chunk data has the framing
/// removed, and the last chunk has size zero.
#[test]
fn chunked_response_of_section_7_1_3() {
    let wire = vector("res-7.1-chunked.http");
    let played = play(GET_REQUEST, &wire, false);
    assert_eq!(
        played.server,
        vec![
            Event::ResponseHead(response_head(
                &wire,
                0,
                Version::Http11,
                200,
                "OK",
                vec![field("Transfer-Encoding", "chunked")],
            )),
            start(res_ref(0), BodyFraming::Chunked),
            data(res_ref(0), "Wikipediainchunks0123456789"),
            end(res_ref(0)),
        ]
    );
}

/// Section 7.1.1: chunk extensions are accepted, ignored, and not part of the data.
#[test]
fn chunk_extensions_of_section_7_1_1() {
    let wire = vector("res-7.1.1-chunk-ext.http");
    let played = play(GET_REQUEST, &wire, false);
    assert_eq!(
        played.server,
        vec![
            Event::ResponseHead(response_head(
                &wire,
                0,
                Version::Http11,
                200,
                "OK",
                vec![field("Transfer-Encoding", "chunked")],
            )),
            start(res_ref(0), BodyFraming::Chunked),
            data(res_ref(0), "hello world"),
            end(res_ref(0)),
        ]
    );
}

/// Section 7.1.2: every trailer field after the last chunk is reported, in order.
#[test]
fn chunked_trailers_of_section_7_1_2() {
    let wire = vector("res-7.1.2-trailers.http");
    let played = play(GET_REQUEST, &wire, false);
    assert_eq!(
        played.server,
        vec![
            Event::ResponseHead(response_head(
                &wire,
                0,
                Version::Http11,
                200,
                "OK",
                vec![
                    field("Transfer-Encoding", "chunked"),
                    field("Trailer", "Expires, X-Check"),
                ],
            )),
            start(res_ref(0), BodyFraming::Chunked),
            data(res_ref(0), "data"),
            end_with(
                res_ref(0),
                vec![
                    field("Expires", "Wed, 21 Oct 2015 07:28:00 GMT"),
                    field("X-Check", "ok"),
                ],
            ),
        ]
    );
}

/// Section 7.1: a chunked request body with a trailer section.
#[test]
fn chunked_request_with_trailer_of_section_7_1() {
    let wire = vector("req-7.1-chunked-trailer.http");
    let played = play(&wire, b"", false);
    let head_len = head_length(&wire);
    assert_eq!(
        played.client,
        vec![
            request_head(
                &wire,
                head_len,
                0,
                0,
                "POST",
                "/upload",
                Version::Http11,
                vec![
                    field("Host", "www.example.org"),
                    field("Transfer-Encoding", "chunked"),
                    field("Trailer", "Digest"),
                ],
            ),
            start(req_ref(0), BodyFraming::Chunked),
            data(req_ref(0), "hello world"),
            end_with(req_ref(0), vec![field("Digest", "abc123")]),
        ]
    );
}

/// A chunked body cut inside a chunk is reported as incomplete, with the bytes received.
#[test]
fn truncated_chunked_body_is_incomplete() {
    let wire = vector("res-7.1-chunked.http");
    // Keep the head, the chunks "Wiki" and "pedia", and 3 bytes of the 8-byte chunk.
    let cut = wire
        .windows(9)
        .position(|w| w == b"8\r\ninchun")
        .expect("vector has the third chunk")
        + 3
        + 3;
    let mut parser_events = Vec::new();
    let mut parser = mitm_http1::Parser::new();
    parser.push(C2S, GET_REQUEST, &mut parser_events);
    parser.push(Direction::ServerToClient, &wire[..cut], &mut parser_events);
    parser.end(Direction::ServerToClient, &mut parser_events);
    let tail: Vec<&Event> = parser_events
        .iter()
        .filter(|e| matches!(e, Event::IncompleteBody(_)))
        .collect();
    assert_eq!(
        tail,
        vec![&Event::IncompleteBody(IncompleteBody {
            message: res_ref(0),
            received: 12,
        })]
    );
}

// ---------------------------------------------------------------------------
// Interim responses, upgrade, and CONNECT (RFC 9110, as RFC 9112 section 9 refers)
// ---------------------------------------------------------------------------

/// A 100 response is an interim event for the pending request, then the final response.
#[test]
fn interim_response_precedes_final_response() {
    let wire = vector("res-interim-100.http");
    let played = play(GET_REQUEST, &wire, false);
    let interim_len = head_length(&wire);
    let final_wire = &wire[interim_len..];
    let final_head = ResponseHead {
        offset: interim_len as u64,
        ..response_head(
            final_wire,
            0,
            Version::Http11,
            200,
            "OK",
            vec![field("Content-Length", "2")],
        )
    };
    assert_eq!(
        played.server,
        vec![
            Event::Interim(response_head(
                &wire,
                0,
                Version::Http11,
                100,
                "Continue",
                vec![]
            )),
            Event::ResponseHead(final_head),
            start(res_ref(0), BodyFraming::ContentLength(2)),
            data(res_ref(0), "ok"),
            end(res_ref(0)),
        ]
    );
}

/// A 101 response to a request with Upgrade ends HTTP/1.x parsing and names the protocol.
#[test]
fn upgrade_response_switches_protocols() {
    let request = vector("req-upgrade.http");
    let wire = vector("res-101.http");
    let played = play(&request, &wire, false);
    let request_len = request.len() as u64;
    let response_len = wire.len() as u64;
    assert_eq!(
        played.server,
        vec![
            Event::ResponseHead(response_head(
                &wire,
                0,
                Version::Http11,
                101,
                "Switching Protocols",
                vec![
                    field("Connection", "Upgrade"),
                    field("Upgrade", "websocket")
                ],
            )),
            Event::Upgrade(Upgrade {
                ordinal: 0,
                protocols: vec![b("websocket")],
                request_offset: request_len,
                response_offset: response_len,
            }),
        ]
    );
}

/// A 2xx response to CONNECT (section 3.2.3) ends HTTP/1.x parsing with a tunnel event.
#[test]
fn connect_response_opens_a_tunnel() {
    let request = vector("req-3.2.3-connect.http");
    let wire = vector("res-connect-200.http");
    let played = play(&request, &wire, false);
    assert_eq!(
        played.client,
        bodyless_request(
            &request,
            "CONNECT",
            "www.example.com:80",
            Version::Http11,
            vec![field("Host", "www.example.com")],
        )
    );
    let tail = played
        .server
        .last()
        .expect("the server direction emitted events");
    assert_eq!(
        tail,
        &Event::Tunnel(Tunnel {
            ordinal: 0,
            request_offset: request.len() as u64,
            response_offset: wire.len() as u64,
        })
    );
    let head = played
        .server
        .iter()
        .find_map(|e| match e {
            Event::ResponseHead(h) | Event::Interim(h) => Some(h),
            _ => None,
        })
        .expect("a response head");
    assert_eq!(
        (head.status, head.reason.as_ref()),
        (200, &b"Connection Established"[..])
    );
}
