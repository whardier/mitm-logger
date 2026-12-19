//! Feature: mitm-logger-wire-http1, Property 11: Conflicting Content-Length and
//! Transfer-Encoding on a body-bearing message is a terminal error
//!
//! For any body-bearing request or response that carries both a chunked
//! Transfer-Encoding and a Content-Length, or two or more differing Content-Length
//! values, the parser emits an `Error` of kind `ContentLengthWithChunked` or
//! `ConflictingContentLength` and the direction becomes terminal. The same
//! combination on a message that can never have a body (a response to HEAD, 1xx,
//! 204, 304, or a 2xx to CONNECT) is an `Anomaly` of kind
//! `ConflictingFramingHeaders` and the direction stays active.
//!
//! **Validates: Requirements 2.9, 1.11**

mod support;

use mitm_http1::{AnomalyKind, ErrorKind, Event, Version};
use proptest::collection::vec;
use proptest::prelude::*;
use support::{
    BOTH, C2S, MField, Message, S2C, WireOptions, run_steps, whole_steps, write_message,
};

/// The request that follows a no-body conflict, and the response that answers it.
const FOLLOW_REQUEST: &[u8] = b"GET /next HTTP/1.1\r\n\r\n";
const FOLLOW_RESPONSE: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Conflict {
    /// Content-Length together with chunked Transfer-Encoding.
    LengthWithChunked,
    /// Two or more differing Content-Length values.
    DifferingLengths,
}

fn cl_name() -> BoxedStrategy<&'static str> {
    prop_oneof![
        Just("Content-Length"),
        Just("content-length"),
        Just("CONTENT-LENGTH")
    ]
    .boxed()
}

fn te_field() -> BoxedStrategy<MField> {
    (
        prop_oneof![Just("Transfer-Encoding"), Just("transfer-encoding")],
        prop_oneof![Just("chunked"), Just("Chunked"), Just("gzip, CHUNKED")],
    )
        .prop_map(|(name, value)| MField::new(name, value))
        .boxed()
}

/// A conflicting field list, with an unrelated field mixed in at a random place.
fn conflict_fields() -> BoxedStrategy<(Conflict, Vec<MField>)> {
    let lengths = vec((cl_name(), 0u32..100_000), 1..4);
    (
        any::<bool>(),
        lengths,
        te_field(),
        any::<usize>(),
        any::<usize>(),
    )
        .prop_map(|(chunked, lengths, te, te_at, extra_at)| {
            let mut fields: Vec<MField> = lengths
                .iter()
                .map(|(name, n)| MField::new(name, &n.to_string()))
                .collect();
            let conflict = if chunked {
                Conflict::LengthWithChunked
            } else {
                // Make the list differ: a second value distinct from the first.
                let first = lengths.first().map(|(_, n)| *n).unwrap_or(0);
                fields.push(MField::new("Content-Length", &(first + 1).to_string()));
                Conflict::DifferingLengths
            };
            if chunked {
                let at = te_at % (fields.len() + 1);
                fields.insert(at, te);
            }
            let at = extra_at % (fields.len() + 1);
            fields.insert(at, MField::new("X-Extra", "1"));
            (conflict, fields)
        })
        .boxed()
}

fn head_bytes(msg: Message, fields: Vec<MField>) -> Vec<u8> {
    let mut msg = msg.with_fields(fields);
    msg.auto_framing = false;
    write_message(&msg, &WireOptions::default()).bytes
}

fn errors(events: &[Event]) -> Vec<(mitm_http1::Direction, ErrorKind, u64)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Error(err) => Some((err.direction, err.kind, err.offset)),
            _ => None,
        })
        .collect()
}

fn anomalies(events: &[Event], kind: AnomalyKind) -> Vec<u64> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Anomaly(a) if a.kind == kind => Some(a.offset),
            _ => None,
        })
        .collect()
}

fn expected_kind(conflict: Conflict) -> ErrorKind {
    match conflict {
        Conflict::LengthWithChunked => ErrorKind::ContentLengthWithChunked,
        Conflict::DifferingLengths => ErrorKind::ConflictingContentLength,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// **Feature: mitm-logger-wire-http1, Property 11: Conflicting Content-Length
    /// and Transfer-Encoding on a body-bearing message is a terminal error**
    ///
    /// **Validates: Requirements 2.9, 1.11**
    #[test]
    fn body_bearing_conflict_is_a_terminal_error(
        (conflict, fields) in conflict_fields(),
        is_request in any::<bool>(),
        status in prop_oneof![Just(200u16), Just(201), Just(404), Just(500), Just(206)],
        method in prop_oneof![Just("GET"), Just("POST"), Just("PUT")],
        trailing in vec(any::<u8>(), 0..64),
    ) {
        let request = head_bytes(Message::request(method, "/", Version::Http11), if is_request { fields.clone() } else { vec![] });
        let (client, server, direction, head_len) = if is_request {
            let len = request.len();
            (request, Vec::new(), C2S, len)
        } else {
            let response = head_bytes(Message::response(status, "R", Version::Http11), fields.clone());
            let len = response.len();
            let mut server = response;
            server.extend_from_slice(&trailing);
            (request, server, S2C, len)
        };
        let mut client = client;
        if is_request {
            client.extend_from_slice(&trailing);
        }
        let run = run_steps(&whole_steps(&client, &server, false), &BOTH);

        let errs = errors(&run.events);
        prop_assert_eq!(errs.len(), 1, "events: {:?}", run.events);
        let (dir, kind, offset) = errs[0];
        prop_assert_eq!(dir, direction);
        prop_assert_eq!(kind, expected_kind(conflict));
        prop_assert!(offset < head_len as u64, "offset {} outside head of {}", offset, head_len);

        // No body is framed for the message and nothing follows the error in that
        // direction, whatever bytes arrive afterwards.
        let after_error = run.events.iter().skip_while(|e| !matches!(e, Event::Error(_)));
        for event in after_error.skip(1) {
            prop_assert!(event.direction() != direction, "event after terminal error: {:?}", event);
        }
        prop_assert!(!run.events.iter().any(|e| matches!(e, Event::BodyStart(b) if b.message.direction == direction)));
        prop_assert!(anomalies(&run.events, AnomalyKind::ConflictingFramingHeaders).is_empty());
    }

    /// **Feature: mitm-logger-wire-http1, Property 11: Conflicting Content-Length
    /// and Transfer-Encoding on a body-bearing message is a terminal error**
    ///
    /// The no-body counterpart: an anomaly, no error, and parsing continues.
    ///
    /// **Validates: Requirements 2.9, 1.11**
    #[test]
    fn bodyless_conflict_is_an_anomaly(
        (_conflict, fields) in conflict_fields(),
        case in 0usize..4,
        interim in 100u16..200,
    ) {
        // (request method, response status, whether the connection continues)
        let (method, status) = match case {
            0 => ("HEAD", 200u16),
            1 => ("GET", 204),
            2 => ("GET", 304),
            _ => ("GET", if interim == 101 { 100 } else { interim }),
        };
        let request = head_bytes(Message::request(method, "/", Version::Http11), vec![]);
        let response = head_bytes(Message::response(status, "R", Version::Http11), fields);
        let head_len = response.len() as u64;

        let mut client = request;
        client.extend_from_slice(FOLLOW_REQUEST);
        let mut server = response;
        if case == 3 {
            // An Interim_Response is followed by the final response.
            server.extend_from_slice(FOLLOW_RESPONSE);
        }
        server.extend_from_slice(FOLLOW_RESPONSE);
        let run = run_steps(&whole_steps(&client, &server, false), &BOTH);

        prop_assert!(errors(&run.events).is_empty(), "events: {:?}", run.events);
        let found = anomalies(&run.events, AnomalyKind::ConflictingFramingHeaders);
        prop_assert_eq!(found.len(), 1, "events: {:?}", run.events);
        prop_assert!(found[0] < head_len);

        // The direction stayed active: the response after the conflict is parsed.
        let heads = run
            .events
            .iter()
            .filter(|e| matches!(e, Event::ResponseHead(_) | Event::Interim(_)))
            .count();
        prop_assert!(heads >= 2, "events: {:?}", run.events);
    }

    /// **Feature: mitm-logger-wire-http1, Property 11: Conflicting Content-Length
    /// and Transfer-Encoding on a body-bearing message is a terminal error**
    ///
    /// A 2xx response to CONNECT never has a body, so the conflict is an anomaly.
    ///
    /// **Validates: Requirements 2.9, 1.11**
    #[test]
    fn connect_2xx_conflict_is_an_anomaly(
        (_conflict, fields) in conflict_fields(),
        status in 200u16..300,
    ) {
        let request = head_bytes(Message::request("CONNECT", "example.com:443", Version::Http11), vec![]);
        let response = head_bytes(Message::response(status, "R", Version::Http11), fields);
        let run = run_steps(&whole_steps(&request, &response, false), &BOTH);

        prop_assert!(errors(&run.events).is_empty(), "events: {:?}", run.events);
        prop_assert_eq!(
            anomalies(&run.events, AnomalyKind::ConflictingFramingHeaders).len(),
            1,
            "events: {:?}",
            run.events
        );
    }
}
