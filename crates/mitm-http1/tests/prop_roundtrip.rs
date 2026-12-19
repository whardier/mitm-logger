//! Feature: mitm-logger-wire-http1, Property 4: Round-trip reconstruction of message structure
//!
//! For any valid conversation, written with any mix of tolerated deviations, the
//! events the parser emits are printed back with `print_head`, `print_chunk`, and
//! `print_trailer`, and the printed bytes are parsed again. The structure of the two
//! parses is equal after discarding `raw`, offsets, and anomalies, and after the
//! deviations that only change form (folding, whitespace before the colon) are
//! replaced by their canonical form in the first parse.
//!
//! **Validates: Requirements 1.9**

mod support;

use bytes::Bytes;
use mitm_http1::{
    BodyFraming, Direction, Event, Field, HeadView, print_chunk, print_head, print_trailer,
};
use proptest::collection::vec;
use proptest::prelude::*;
use support::*;

fn is_ows(byte: u8) -> bool {
    byte == b' ' || byte == b'\t'
}

/// The canonical form of a field: no whitespace before the colon, and each folded
/// line break (and the whitespace that continues the line) replaced by one SP.
fn canonical_field(field: &Field) -> Field {
    let name_len = field
        .name
        .iter()
        .rposition(|b| !is_ows(*b))
        .map_or(0, |i| i + 1);
    let mut value = Vec::with_capacity(field.value.len());
    let mut iter = field.value.iter().copied().peekable();
    while let Some(byte) = iter.next() {
        if byte != b'\r' && byte != b'\n' {
            value.push(byte);
            continue;
        }
        if byte == b'\r' && iter.peek() == Some(&b'\n') {
            iter.next();
        }
        while iter.peek().copied().is_some_and(is_ows) {
            iter.next();
        }
        value.push(b' ');
    }
    Field {
        name: field.name.slice(..name_len),
        value: Bytes::from(value),
    }
}

fn canonical_fields(fields: &[Field]) -> Vec<Field> {
    fields.iter().map(canonical_field).collect()
}

/// Replaces deviations that only change form by their canonical form.
fn normalize(events: &[Event]) -> Vec<Event> {
    // Anomalies are dropped first, so body data they split is merged afterwards.
    canonical(&strip_positions(events))
        .into_iter()
        .map(|event| match event {
            Event::RequestHead(mut h) => {
                h.fields = canonical_fields(&h.fields);
                Event::RequestHead(h)
            }
            Event::ResponseHead(mut h) => {
                h.fields = canonical_fields(&h.fields);
                Event::ResponseHead(h)
            }
            Event::Interim(mut h) => {
                h.fields = canonical_fields(&h.fields);
                Event::Interim(h)
            }
            Event::BodyEnd(mut e) => {
                e.trailers = canonical_fields(&e.trailers);
                Event::BodyEnd(e)
            }
            other => other,
        })
        .collect()
}

/// Prints the events of one direction back to wire bytes.
fn print_direction(events: &[Event], direction: Direction) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunked = false;
    for event in events.iter().filter(|e| e.direction() == direction) {
        match event {
            Event::RequestHead(h) => out.extend_from_slice(&print_head(&HeadView::Request(h))),
            Event::ResponseHead(h) | Event::Interim(h) => {
                out.extend_from_slice(&print_head(&HeadView::Response(h)));
            }
            Event::BodyStart(s) => chunked = s.framing == BodyFraming::Chunked,
            Event::BodyData(d) if chunked => {
                if !d.data.is_empty() {
                    out.extend_from_slice(&print_chunk(&d.data));
                }
            }
            Event::BodyData(d) => out.extend_from_slice(&d.data),
            Event::BodyEnd(e) if chunked => out.extend_from_slice(&print_trailer(&e.trailers)),
            _ => {}
        }
    }
    out
}

/// Any number of ordinary exchanges, then a last one that may be framed `UntilClose`.
fn closing_conversation() -> BoxedStrategy<Conversation> {
    (vec(exchange(false, true), 0..3), exchange(true, true))
        .prop_map(|(mut exchanges, last)| {
            exchanges.push(last);
            Conversation {
                exchanges,
                ending: Ending::Close,
            }
        })
        .boxed()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn print_and_reparse_preserves_structure(conversation in closing_conversation()) {
        let rendered = render(&conversation);
        let first = run_steps(&whole_steps(&rendered.client, &rendered.server, false), &BOTH);

        let client = print_direction(&first.events, C2S);
        let server = print_direction(&first.events, S2C);
        let second = run_steps(&whole_steps(&client, &server, false), &BOTH);

        let (first_c, first_s) = canonical_by_direction(&first.events);
        let (second_c, second_s) = canonical_by_direction(&second.events);
        prop_assert_eq!(normalize(&second_c), normalize(&first_c));
        prop_assert_eq!(normalize(&second_s), normalize(&first_s));
    }
}
