//! Property tests for terminal errors, and (task 9.9) for the never-panics property.
//!
//! **Feature: mitm-logger-wire-http1, Property 8: An error event ends the direction,
//! names the first offending byte, and silences further input**
//!
//! For any valid prefix of a direction's byte stream followed by an input that leaves
//! the framing undeterminable, `Parser` emits exactly one `Error` event whose `offset`
//! is the stream offset of the first offending byte, the direction becomes
//! `Terminal`, and any further bytes pushed to that direction, or `end`, produce no
//! further events for it. The other direction keeps producing the events it would
//! have produced without the error.
//!
//! **Validates: Requirements 1.4, 1.5**

mod support;

use mitm_http1::{Direction, DirectionState, ErrorKind, Event};
use proptest::collection::vec;
use proptest::prelude::*;
use support::*;

/// One undeterminable input: `valid_part` is well formed up to the offending byte,
/// which is the first byte of `bad_part`.
struct Case {
    valid_part: &'static [u8],
    bad_part: &'static [u8],
    kind: ErrorKind,
}

const fn case(valid_part: &'static [u8], bad_part: &'static [u8], kind: ErrorKind) -> Case {
    Case {
        valid_part,
        bad_part,
        kind,
    }
}

/// Inputs for the request direction, appended at a message boundary.
const REQUEST_CASES: &[Case] = &[
    case(b"", b"\x16\x03\x01", ErrorKind::InvalidRequestLine),
    case(
        b"GET /",
        b"\x01 HTTP/1.1\r\n\r\n",
        ErrorKind::InvalidRequestLine,
    ),
    case(b"GET / ", b"HTTP/2.0\r\n\r\n", ErrorKind::InvalidVersion),
    case(
        b"GET / HTTP/1.1\r\n",
        b"(x: v\r\n\r\n",
        ErrorKind::InvalidFieldLine,
    ),
    case(
        b"POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: ",
        b"2\r\n\r\n",
        ErrorKind::ConflictingContentLength,
    ),
    case(
        b"POST / HTTP/1.1\r\nContent-Length: ",
        b"x\r\n\r\n",
        ErrorKind::InvalidContentLength,
    ),
    case(
        b"POST / HTTP/1.1\r\nContent-Length: 1\r\n",
        b"Transfer-Encoding: chunked\r\n\r\n",
        ErrorKind::ContentLengthWithChunked,
    ),
    case(
        b"POST / HTTP/1.1\r\nTransfer-Encoding: ",
        b"gzip\r\n\r\n",
        ErrorKind::UnsupportedTransferEncoding,
    ),
    case(
        b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
        b"zz\r\n",
        ErrorKind::InvalidChunkSize,
    ),
    case(
        b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nA",
        b"XY",
        ErrorKind::InvalidChunkFraming,
    ),
];

/// Inputs for the response direction, appended at a message boundary.
const RESPONSE_CASES: &[Case] = &[
    case(b"", b"\x16\x03\x01", ErrorKind::InvalidStatusLine),
    case(b"", b"HTTP/2 200 OK\r\n\r\n", ErrorKind::InvalidVersion),
    case(
        b"HTTP/1.1 200 OK\r\n",
        b"(x: v\r\n\r\n",
        ErrorKind::InvalidFieldLine,
    ),
    case(
        b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: ",
        b"2\r\n\r\n",
        ErrorKind::ConflictingContentLength,
    ),
    case(
        b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n",
        b"Transfer-Encoding: chunked\r\n\r\n",
        ErrorKind::ContentLengthWithChunked,
    ),
    case(
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
        b"zz\r\n",
        ErrorKind::InvalidChunkSize,
    ),
];

/// A request that the extra response of the response-direction cases answers.
const EXTRA_REQUEST: &[u8] = b"GET /extra HTTP/1.1\r\n\r\n";

fn errors_in(events: &[Event], direction: Direction) -> Vec<mitm_http1::ParseError> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Error(err) if err.direction == direction => Some(err.clone()),
            _ => None,
        })
        .collect()
}

fn count_in(events: &[Event], direction: Direction) -> usize {
    events.iter().filter(|e| e.direction() == direction).count()
}

/// The shared terminal-state assertion: `direction` holds exactly one error with the
/// expected kind and offset, is `Terminal`, and stays silent for further input.
fn assert_terminal(
    run: Run,
    direction: Direction,
    expected_offset: usize,
    expected_kind: ErrorKind,
    further: &[u8],
) -> Result<Run, TestCaseError> {
    let Run {
        mut events,
        mut parser,
    } = run;
    let errors = errors_in(&events, direction);
    prop_assert_eq!(errors.len(), 1, "events: {:?}", events);
    prop_assert_eq!(errors[0].offset, expected_offset as u64);
    prop_assert_eq!(errors[0].kind, expected_kind);
    prop_assert_eq!(parser.state(direction), DirectionState::Terminal);

    let before = count_in(&events, direction);
    parser.push(direction, further, &mut events);
    parser.push(direction, b"GET / HTTP/1.1\r\n\r\n", &mut events);
    parser.push(
        direction,
        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
        &mut events,
    );
    parser.end(direction, &mut events);
    prop_assert_eq!(count_in(&events, direction), before);
    prop_assert_eq!(parser.state(direction), DirectionState::Terminal);
    Ok(Run { events, parser })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn request_error_is_terminal_and_server_continues(
        exchange in exchange(false, false),
        index in 0..REQUEST_CASES.len(),
        client_cuts in cuts(),
        server_cuts in cuts(),
        order in order(),
        further in vec(any::<u8>(), 0..64),
    ) {
        let case = &REQUEST_CASES[index];
        let rendered = render(&Conversation::single(exchange));

        let mut client = rendered.client.clone();
        client.extend_from_slice(case.valid_part);
        let expected_offset = client.len();
        client.extend_from_slice(case.bad_part);

        let steps = interleave(
            split_bytes(&client, &client_cuts),
            split_bytes(&rendered.server, &server_cuts),
            &order,
        );
        let run = run_steps(&steps, &BOTH);
        let run = assert_terminal(run, C2S, expected_offset, case.kind, &further)?;

        // The server direction still reports the response to the valid prefix.
        let (_, server) = canonical_by_direction(&run.events);
        prop_assert_eq!(server, canonical(&rendered.expected_server));
        prop_assert_eq!(errors_in(&run.events, S2C).len(), 0);
    }

    #[test]
    fn response_error_is_terminal_and_client_continues(
        exchange in exchange(false, false),
        index in 0..RESPONSE_CASES.len(),
        client_cuts in cuts(),
        server_cuts in cuts(),
        order in order(),
        further in vec(any::<u8>(), 0..64),
    ) {
        let case = &RESPONSE_CASES[index];
        let rendered = render(&Conversation::single(exchange));

        let mut client = rendered.client.clone();
        client.extend_from_slice(EXTRA_REQUEST);
        let mut server = rendered.server.clone();
        server.extend_from_slice(case.valid_part);
        let expected_offset = server.len();
        server.extend_from_slice(case.bad_part);

        let steps = interleave(
            split_bytes(&client, &client_cuts),
            split_bytes(&server, &server_cuts),
            &order,
        );
        let run = run_steps(&steps, &BOTH);
        let run = assert_terminal(run, S2C, expected_offset, case.kind, &further)?;

        // The client direction still reports every request, including the extra one.
        let baseline = run_steps(
            &[Step { direction: C2S, data: client.clone() }],
            &BOTH,
        );
        let (client_events, _) = canonical_by_direction(&run.events);
        let (baseline_events, _) = canonical_by_direction(&baseline.events);
        prop_assert_eq!(client_events, baseline_events);
        prop_assert_eq!(errors_in(&run.events, C2S).len(), 0);
    }
}
