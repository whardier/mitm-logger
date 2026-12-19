//! Feature: mitm-logger-wire-http1, Property 13: Incomplete input at connection end
//! is reported with the bytes received
//!
//! For any valid head followed by a `ContentLength` or `Chunked` body of which only
//! a strict prefix is delivered before `Parser::end`, the parser emits
//! `IncompleteBody` with `received` equal to the body bytes delivered as `BodyData`,
//! and no `BodyEnd` for that message. An end strictly inside a head emits
//! `IncompleteHead` with `received` equal to the head bytes delivered.
//!
//! **Validates: Requirements 2.12**

mod support;

use mitm_http1::{BodyFraming, Direction, Event, Version};
use proptest::prelude::*;
use support::{
    Body, C2S, Message, ReqMethod, S2C, Step, Wire, chunked_body, cuts, fields, fixed_body, method,
    response, run_steps, split_bytes, target, version, write_message,
};

/// A message whose body is a `ContentLength` or `Chunked` body, as a request or as
/// a response to a plain GET.
fn body_message() -> BoxedStrategy<(Direction, Message)> {
    let request = (
        method(),
        target(),
        version(),
        fields(3),
        prop_oneof![fixed_body(), chunked_body()],
    )
        .prop_map(|(method, target, version, fields, body)| {
            let body = match (body, version) {
                (Body::Chunked { chunks, .. }, Version::Http10) => Body::Fixed(chunks.concat()),
                (body, _) => body,
            };
            (
                C2S,
                Message::request(&method, &target, version)
                    .with_fields(fields)
                    .with_body(body),
            )
        });
    let reply = response(ReqMethod::Other, false).prop_map(|msg| (S2C, msg));
    prop_oneof![request, reply]
        .prop_filter(
            "needs a framed, non-empty-fixed body",
            |(_, msg)| match &msg.body {
                Body::Fixed(bytes) => !bytes.is_empty(),
                Body::Chunked { .. } => true,
                _ => false,
            },
        )
        .boxed()
}

/// Body bytes (framing removed) that lie within the first `cut` bytes of the wire.
fn delivered_body(wire: &Wire, cut: usize) -> u64 {
    wire.body_segments
        .iter()
        .map(|&(start, len)| cut.saturating_sub(start).min(len) as u64)
        .sum()
}

/// The pushes of one direction: the full request first when the truncated message
/// is a response, so that the response has a request to answer.
fn steps_for(direction: Direction, prefix: &[u8], cut_plan: &[usize]) -> Vec<Step> {
    let mut steps = Vec::new();
    if direction == S2C {
        steps.push(Step {
            direction: C2S,
            data: b"GET / HTTP/1.1\r\n\r\n".to_vec(),
        });
    }
    for piece in split_bytes(prefix, cut_plan) {
        steps.push(Step {
            direction,
            data: piece,
        });
    }
    steps
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn truncated_body_is_incomplete_with_received_count(
        (direction, msg) in body_message(),
        pick in any::<usize>(),
        plan in cuts(),
    ) {
        let wire = write_message(&msg, &Default::default());
        let span = wire.bytes.len() - wire.head_end;
        // Strictly before the end of the message, at or after the end of the head.
        let cut = wire.head_end + pick % span;
        let steps = steps_for(direction, &wire.bytes[..cut], &plan);
        let run = run_steps(&steps, &[direction]);

        let expected = delivered_body(&wire, cut);
        let streamed: u64 = run.events.iter().filter_map(|e| match e {
            Event::BodyData(d) if d.message.direction == direction => Some(d.data.len() as u64),
            _ => None,
        }).sum();
        prop_assert_eq!(streamed, expected);

        let incomplete: Vec<u64> = run.events.iter().filter_map(|e| match e {
            Event::IncompleteBody(i) if i.message.direction == direction => Some(i.received),
            _ => None,
        }).collect();
        prop_assert_eq!(incomplete, vec![expected]);

        let ended = run.events.iter().any(|e| {
            matches!(e, Event::BodyEnd(b) if b.message.direction == direction)
        });
        prop_assert!(!ended, "no BodyEnd for a truncated message");
        let has_head_incomplete = run.events.iter().any(|e| matches!(e, Event::IncompleteHead(_)));
        prop_assert!(!has_head_incomplete);

        let started = run.events.iter().any(|e| match e {
            Event::BodyStart(b) if b.message.direction == direction => {
                matches!(
                    (&b.framing, &msg.body),
                    (BodyFraming::ContentLength(_), Body::Fixed(_))
                        | (BodyFraming::Chunked, Body::Chunked { .. })
                )
            }
            _ => false,
        });
        prop_assert!(started, "BodyStart of the expected framing precedes the end");
    }

    #[test]
    fn end_inside_head_is_incomplete_head_with_received_count(
        (direction, msg) in body_message(),
        pick in any::<usize>(),
        plan in cuts(),
    ) {
        let wire = write_message(&msg, &Default::default());
        // At least one byte, and strictly before the end of the head.
        let cut = 1 + pick % (wire.head_end - 1);
        let steps = steps_for(direction, &wire.bytes[..cut], &plan);
        let run = run_steps(&steps, &[direction]);

        let heads: Vec<(u64, u64)> = run.events.iter().filter_map(|e| match e {
            Event::IncompleteHead(h) if h.direction == direction => Some((h.offset, h.received)),
            _ => None,
        }).collect();
        prop_assert_eq!(heads, vec![(0, cut as u64)]);

        let others = run.events.iter().any(|e| matches!(
            e,
            Event::BodyStart(_) | Event::BodyData(_) | Event::BodyEnd(_) | Event::IncompleteBody(_)
        ) && e.direction() == direction);
        prop_assert!(!others, "nothing but IncompleteHead for a head cut short");
    }
}
