//! Feature: mitm-logger-wire-http1, Property 6: Body length is determined per RFC 9112
//! section 6
//!
//! For any response status code and request method pair and for any combination of a
//! present-or-absent Content-Length and a present-or-absent chunked Transfer-Encoding
//! that is not itself a framing conflict, the `BodyFraming` that `Parser` reports
//! equals the value the reference table of RFC 9112 sections 6.1 to 6.3 assigns:
//! `None` for a response to HEAD and for 1xx (other than 101), 204, and 304, and for
//! a 2xx response to CONNECT; `Chunked` when chunked Transfer-Encoding with no
//! conflict is present; `ContentLength(n)` when only a well-formed Content-Length is
//! present; and `UntilClose` for any other response with neither header, with a
//! request in the equivalent case instead framed as `None`.
//!
//! **Validates: Requirements 2.3**
//!
//! Feature: mitm-logger-wire-http1, Property 7: Chunked bodies are de-framed and
//! Trailer fields are captured
//!
//! For any sequence of chunk payloads and any Trailer field list, a chunked message
//! body parses into `BodyData` events whose concatenated bytes equal the
//! concatenation of the chunk payloads, with no chunk-size line or CRLF framing
//! byte present, followed by a `BodyEnd` whose `trailers` equal the Trailer list in
//! order. Chunk extensions are ignored and do not reach the body bytes.
//!
//! **Validates: Requirements 2.4**

mod support;

use mitm_http1::{BodyFraming, Event, Version};
use proptest::collection::vec;
use proptest::prelude::*;
use support::{
    BOTH, Body, C2S, MField, Message, ReqMethod, S2C, Step, WireOptions, bodyless_status,
    expected_framing, fields, interim_status, run_steps, write_message,
};

/// The framing headers a message carries: neither, only Content-Length, or only
/// chunked Transfer-Encoding. The conflicting combination is Property 11's.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Headers {
    Neither,
    ContentLength(Vec<u8>),
    Chunked(Vec<Vec<u8>>),
}

fn headers() -> BoxedStrategy<Headers> {
    prop_oneof![
        Just(Headers::Neither),
        vec(any::<u8>(), 0..32).prop_map(Headers::ContentLength),
        vec(vec(any::<u8>(), 1..16), 0..3).prop_map(Headers::Chunked),
    ]
    .boxed()
}

fn request_method() -> BoxedStrategy<&'static str> {
    prop_oneof![
        Just("GET"),
        Just("POST"),
        Just("PUT"),
        Just("HEAD"),
        Just("CONNECT"),
    ]
    .boxed()
}

fn status() -> BoxedStrategy<u16> {
    // 101 is left out: it switches protocols, which Property 3's upgrade cases cover.
    prop_oneof![
        Just(100u16),
        Just(102),
        Just(103),
        Just(200),
        Just(201),
        Just(204),
        Just(206),
        Just(301),
        Just(304),
        Just(404),
        Just(500),
    ]
    .boxed()
}

/// A message whose framing fields are written by hand (no `auto_framing`), with a
/// body that agrees with them unless the message cannot carry one.
fn message(base: Message, headers: &Headers, bodyless: bool, request: bool) -> Message {
    let (field, body) = match headers {
        Headers::Neither if request || bodyless => (None, Body::Empty),
        Headers::Neither => (None, Body::UntilClose(b"until-close".to_vec())),
        Headers::ContentLength(bytes) => (
            Some(MField::new("Content-Length", &bytes.len().to_string())),
            if bodyless {
                Body::Empty
            } else {
                Body::Fixed(bytes.clone())
            },
        ),
        Headers::Chunked(chunks) => (
            Some(MField::new("Transfer-Encoding", "chunked")),
            if bodyless {
                Body::Empty
            } else {
                Body::Chunked {
                    chunks: chunks.clone(),
                    trailers: Vec::new(),
                }
            },
        ),
    };
    let mut msg = base
        .with_fields(field.into_iter().collect())
        .with_body(body);
    msg.auto_framing = false;
    msg
}

fn version_for(headers: &Headers, wanted: Version) -> Version {
    // HTTP/1.0 has no chunked coding.
    match headers {
        Headers::Chunked(_) => Version::Http11,
        _ => wanted,
    }
}

fn body_start_framing(events: &[Event], direction: mitm_http1::Direction) -> Option<BodyFraming> {
    events.iter().find_map(|event| match event {
        Event::BodyStart(start) if start.message.direction == direction => Some(start.framing),
        _ => None,
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn response_framing_follows_the_reference_table(
        method in request_method(),
        status in status(),
        headers in headers(),
        resp_version in prop_oneof![Just(Version::Http10), Just(Version::Http11)],
    ) {
        let class = ReqMethod::of(method.as_bytes());
        let request = Message::request(method, "/x", Version::Http11)
            .with_body(Body::Empty);
        let resp_version = version_for(&headers, resp_version);
        let connect_ok = class == ReqMethod::Connect && (200..300).contains(&status);
        let bodyless = bodyless_status(status) || class == ReqMethod::Head || connect_ok;
        let response = message(
            Message::response(status, "Reason", resp_version),
            &headers,
            bodyless,
            false,
        );

        let request_wire = write_message(&request, &WireOptions::default());
        let response_wire = write_message(&response, &WireOptions::default());
        let steps = vec![
            Step { direction: C2S, data: request_wire.bytes.to_vec() },
            Step { direction: S2C, data: response_wire.bytes.to_vec() },
        ];
        let run = run_steps(&steps, &BOTH);

        let expected = expected_framing(&response, class);
        prop_assert!(expected.is_some());
        if interim_status(status) {
            // An Interim_Response has no body: the parser reports it as `Interim`,
            // with no BodyStart, which is the table's `None` for 1xx.
            prop_assert_eq!(expected, Some(BodyFraming::None));
            let interims = run.events.iter().filter(|e| matches!(e, Event::Interim(_))).count();
            prop_assert_eq!(interims, 1);
            prop_assert_eq!(body_start_framing(&run.events, S2C), None);
        } else if connect_ok {
            // A 2xx answer to CONNECT ends HTTP framing: the parser reports a
            // `Tunnel`, with no BodyStart, which is the table's `None`.
            prop_assert_eq!(expected, Some(BodyFraming::None));
            let tunnels = run.events.iter().filter(|e| matches!(e, Event::Tunnel(_))).count();
            prop_assert_eq!(tunnels, 1);
            prop_assert_eq!(body_start_framing(&run.events, S2C), None);
        } else {
            prop_assert_eq!(body_start_framing(&run.events, S2C), expected);
        }
    }

    #[test]
    fn request_framing_follows_the_reference_table(
        method in request_method(),
        headers in headers(),
        version in prop_oneof![Just(Version::Http10), Just(Version::Http11)],
    ) {
        let version = version_for(&headers, version);
        let request = message(
            Message::request(method, "/x", version),
            &headers,
            false,
            true,
        );
        let wire = write_message(&request, &WireOptions::default());
        let steps = vec![Step { direction: C2S, data: wire.bytes.to_vec() }];
        let run = run_steps(&steps, &BOTH);

        let expected = expected_framing(&request, ReqMethod::Other);
        prop_assert!(expected.is_some());
        prop_assert_eq!(body_start_framing(&run.events, C2S), expected);
    }

    #[test]
    fn chunked_bodies_are_deframed_and_trailers_captured(
        is_request in any::<bool>(),
        chunks in vec(vec(any::<u8>(), 1..24), 0..5),
        trailers in fields(3),
        chunk_extension in any::<bool>(),
        chunk_bare_lf in any::<bool>(),
    ) {
        let body = Body::Chunked { chunks: chunks.clone(), trailers: trailers.clone() };
        let (head, direction) = if is_request {
            (Message::request("POST", "/x", Version::Http11), C2S)
        } else {
            (Message::response(200, "OK", Version::Http11), S2C)
        };
        let msg = head.with_body(body);
        let opts = WireOptions { chunk_extension, chunk_bare_lf, ..WireOptions::default() };
        let wire = write_message(&msg, &opts);

        let mut steps = Vec::new();
        if !is_request {
            let request = Message::request("GET", "/x", Version::Http11).with_body(Body::Empty);
            let request_wire = write_message(&request, &WireOptions::default());
            steps.push(Step { direction: C2S, data: request_wire.bytes.to_vec() });
        }
        steps.push(Step { direction, data: wire.bytes.to_vec() });
        let run = run_steps(&steps, &BOTH);

        let mut data = Vec::new();
        let mut ends = Vec::new();
        for event in &run.events {
            match event {
                Event::BodyData(d) if d.message.direction == direction => {
                    data.extend_from_slice(&d.data);
                }
                Event::BodyEnd(e) if e.message.direction == direction => ends.push(e),
                Event::Error(_) | Event::IncompleteBody(_) | Event::IncompleteHead(_) => {
                    prop_assert!(false, "unexpected event {:?}", event);
                }
                _ => {}
            }
        }
        prop_assert_eq!(data, chunks.concat());
        prop_assert_eq!(ends.len(), 1);
        let expected: Vec<_> = trailers.iter().map(MField::to_field).collect();
        prop_assert_eq!(&ends[0].trailers, &expected);
        prop_assert_eq!(
            body_start_framing(&run.events, direction),
            Some(BodyFraming::Chunked)
        );
    }
}
