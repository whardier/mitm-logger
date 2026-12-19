//! Feature: mitm-logger-wire-http1, Property 12: Buffered memory is bounded by
//! undelivered input, not by message size
//!
//! Before a head's blank line is seen, `buffered_bytes()` never exceeds the head
//! bytes delivered so far. Once the body has started, it stays under a constant
//! that does not depend on the body length or on how much of it was delivered.
//!
//! **Validates: Requirements 1.6**

mod support;

use mitm_http1::{Direction, Event, Parser};
use proptest::collection::vec;
use proptest::prelude::*;
use support::{C2S, S2C};

/// Upper bound on what a body decoder may hold between calls: one partial
/// chunk-size line or chunk terminator. Far below any generated body.
const BODY_BUFFER_BOUND: usize = 64;

/// Cuts `bytes` into non-empty pieces at the given offsets.
fn pieces(bytes: &[u8], cuts: &[usize]) -> Vec<Vec<u8>> {
    let mut points: Vec<usize> = cuts
        .iter()
        .map(|cut| cut % (bytes.len() + 1))
        .filter(|cut| *cut > 0 && *cut < bytes.len())
        .collect();
    points.sort_unstable();
    points.dedup();
    let mut out = Vec::new();
    let mut start = 0;
    for point in points {
        out.push(bytes.get(start..point).unwrap_or_default().to_vec());
        start = point;
    }
    out.push(bytes.get(start..).unwrap_or_default().to_vec());
    out
}

/// The body framing under test, with the wire bytes of the whole body.
#[derive(Debug, Clone)]
enum BodyPlan {
    Fixed(Vec<u8>),
    Chunked(Vec<Vec<u8>>),
}

impl BodyPlan {
    fn length_field(&self) -> String {
        match self {
            BodyPlan::Fixed(body) => format!("Content-Length: {}\r\n", body.len()),
            BodyPlan::Chunked(_) => String::from("Transfer-Encoding: chunked\r\n"),
        }
    }

    fn wire(&self) -> Vec<u8> {
        match self {
            BodyPlan::Fixed(body) => body.clone(),
            BodyPlan::Chunked(chunks) => {
                let mut wire = Vec::new();
                for chunk in chunks {
                    wire.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
                    wire.extend_from_slice(chunk);
                    wire.extend_from_slice(b"\r\n");
                }
                wire.extend_from_slice(b"0\r\n\r\n");
                wire
            }
        }
    }
}

fn body_plan() -> BoxedStrategy<BodyPlan> {
    prop_oneof![
        vec(any::<u8>(), 0..4096).prop_map(BodyPlan::Fixed),
        vec(vec(any::<u8>(), 1..1024), 0..8).prop_map(BodyPlan::Chunked),
    ]
    .boxed()
}

fn extra_fields() -> BoxedStrategy<String> {
    vec(("[A-Za-z][A-Za-z0-9-]{0,15}", "[ -~]{0,40}"), 0..6)
        .prop_map(|fields| {
            fields
                .into_iter()
                .map(|(name, value)| format!("X-{name}: {}\r\n", value.trim()))
                .collect()
        })
        .boxed()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// **Feature: mitm-logger-wire-http1, Property 12: Buffered memory is bounded by undelivered input, not by message size**
    ///
    /// **Validates: Requirements 1.6**
    #[test]
    fn buffering_is_bounded_by_undelivered_input(
        plan in body_plan(),
        extra in extra_fields(),
        is_request in any::<bool>(),
        head_cuts in vec(any::<usize>(), 0..12),
        body_cuts in vec(any::<usize>(), 0..24),
    ) {
        let mut parser = Parser::new();
        let mut out: Vec<Event> = Vec::new();
        let direction: Direction = if is_request { C2S } else { S2C };

        if !is_request {
            // A response needs a pending request; it is complete and holds nothing.
            parser.push(C2S, b"GET / HTTP/1.1\r\nHost: h\r\n\r\n", &mut out);
            prop_assert_eq!(parser.buffered_bytes(), 0);
        }

        let start_line = if is_request {
            "POST /upload HTTP/1.1\r\n"
        } else {
            "HTTP/1.1 200 OK\r\n"
        };
        let head = format!("{start_line}Host: h\r\n{extra}{}\r\n", plan.length_field());
        let head = head.into_bytes();

        // Before the blank line: buffered <= head bytes delivered so far.
        let mut delivered = 0usize;
        for piece in pieces(&head, &head_cuts) {
            parser.push(direction, &piece, &mut out);
            delivered += piece.len();
            prop_assert!(
                parser.buffered_bytes() <= delivered,
                "buffered {} > delivered head bytes {}",
                parser.buffered_bytes(),
                delivered
            );
        }
        // The head is complete: nothing of it is retained.
        prop_assert_eq!(parser.buffered_bytes(), 0);

        // After the body has started: bounded by a constant, whatever the length.
        let body = plan.wire();
        for piece in pieces(&body, &body_cuts) {
            parser.push(direction, &piece, &mut out);
            prop_assert!(
                parser.buffered_bytes() <= BODY_BUFFER_BOUND,
                "buffered {} exceeds constant {} (body wire length {})",
                parser.buffered_bytes(),
                BODY_BUFFER_BOUND,
                body.len()
            );
        }
        prop_assert_eq!(parser.buffered_bytes(), 0);
    }
}
