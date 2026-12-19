//! Feature: mitm-logger-wire-http1, Property 5: Header fields are captured in
//! received order, case, and repetition, independent of folding and line-ending style
//!
//! For any list of header fields with names in any case (and repeated names), values
//! with interior spaces, and an independent choice per field of CRLF or bare LF and
//! of obsolete line folding, the head event carries the same fields in the same
//! order, with each name in its original case and each value equal to the original
//! (a fold collapses to a single space).
//!
//! **Validates: Requirements 1.7, 2.1, 2.2, 2.11**

mod support;

use bytes::Bytes;
use mitm_http1::{Event, Field, Version};
use proptest::collection::vec;
use proptest::prelude::*;
use support::{
    BOTH, FieldWire, MField, Message, WireOptions, cuts, order, run_split, run_steps, whole_steps,
    write_message,
};

/// A name from a small pool in random case, so repeated names are common. The `X-`
/// prefix keeps clear of the fields the parser acts on.
fn name() -> BoxedStrategy<Vec<u8>> {
    "X-[aAbB]{1,2}".prop_map(String::into_bytes).boxed()
}

/// Empty, or words of visible ASCII joined by single SP, so a fold collapses back
/// to the same value.
fn value() -> BoxedStrategy<Vec<u8>> {
    "([!-~]{1,6}( [!-~]{1,6}){0,3})?"
        .prop_map(String::into_bytes)
        .boxed()
}

fn field_list() -> BoxedStrategy<Vec<(MField, FieldWire)>> {
    let one =
        (name(), value(), any::<bool>(), any::<bool>()).prop_map(|(name, value, bare_lf, fold)| {
            (
                MField { name, value },
                FieldWire {
                    bare_lf,
                    fold,
                    space_before_colon: false,
                },
            )
        });
    vec(one, 0..8).boxed()
}

fn head_fields(events: &[Event], request: bool) -> Option<Vec<Field>> {
    events.iter().find_map(|event| match (event, request) {
        (Event::RequestHead(h), true) => Some(h.fields.clone()),
        (Event::ResponseHead(h), false) => Some(h.fields.clone()),
        _ => None,
    })
}

fn expected(list: &[(MField, FieldWire)]) -> Vec<Field> {
    list.iter()
        .map(|(f, _)| Field {
            name: Bytes::copy_from_slice(&f.name),
            value: Bytes::copy_from_slice(&f.value),
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// **Feature: mitm-logger-wire-http1, Property 5: Header fields are captured in
    /// received order, case, and repetition, independent of folding and line-ending
    /// style**
    ///
    /// **Validates: Requirements 1.7, 2.1, 2.2, 2.11**
    #[test]
    fn head_fields_match_the_model(
        list in field_list(),
        is_request in any::<bool>(),
        end_bare_lf in any::<bool>(),
        start_bare_lf in any::<bool>(),
        client_cuts in cuts(),
        pick in order(),
    ) {
        let model_fields: Vec<MField> = list.iter().map(|(f, _)| f.clone()).collect();
        let mut msg = if is_request {
            Message::request("GET", "/", Version::Http11)
        } else {
            Message::response(200, "OK", Version::Http11)
        };
        msg.fields = model_fields;
        // No framing field is added, so the head carries exactly the model fields.
        msg.auto_framing = false;
        let opts = WireOptions {
            fields: list.iter().map(|(_, w)| *w).collect(),
            start_bare_lf,
            end_bare_lf,
            ..WireOptions::default()
        };
        let wire = write_message(&msg, &opts);
        let want = expected(&list);

        // Whole input.
        let (client, server): (&[u8], &[u8]) = if is_request {
            (&wire.bytes, &[])
        } else {
            (&[], &wire.bytes)
        };
        let whole = run_steps(&whole_steps(client, server, false), &BOTH);
        let got = head_fields(&whole.events, is_request);
        prop_assert_eq!(got.as_ref(), Some(&want));

        // The same head split at arbitrary points. A response head needs a request
        // direction only for pairing, so feed one direction.
        let split = if is_request {
            run_split(client, server, &client_cuts, &[], &pick)
        } else {
            run_split(client, server, &[], &client_cuts, &pick)
        };
        let got = head_fields(&split.events, is_request);
        prop_assert_eq!(got.as_ref(), Some(&want));

    }
}
