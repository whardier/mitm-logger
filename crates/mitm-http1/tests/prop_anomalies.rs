//! Feature: mitm-logger-wire-http1, Property 10: Tolerated deviations are reported
//! as anomalies that preserve the original bytes, and parsing continues
//!
//! For any valid message into which exactly one tolerated deviation has been
//! injected, the parser emits exactly one `Anomaly` event with the matching kind and
//! an offset at the first byte of the deviation, the direction stays `Active`, and
//! the head event that follows carries the field or line exactly as received.
//!
//! A second property covers whitespace before the colon of a Content-Length or
//! Transfer-Encoding field on a body-bearing message: the field still frames the
//! message, it is reported as one anomaly, its bytes stay as received, and
//! the events do not depend on how the input is split.
//!
//! **Validates: Requirements 1.11, 2.11, 2.13**

mod support;

use mitm_http1::{Direction, DirectionState, Event};
use proptest::prelude::*;
use support::{
    BOTH, C2S, Conversation, Deviation, Exchange, S2C, canonical, canonical_by_direction, cuts,
    deviation, exchange, inject, order, render, run_split, run_steps, whole_steps, write_message,
};

fn anomalies(events: &[Event], direction: Direction) -> Vec<(mitm_http1::AnomalyKind, u64)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Anomaly(a) if a.direction == direction => Some((a.kind, a.offset)),
            _ => None,
        })
        .collect()
}

/// An exchange with one deviation injected into the request or the response, and
/// the deviation itself. The injected message is the only one that deviates.
fn injected() -> BoxedStrategy<(Exchange, Deviation, bool)> {
    (exchange(false, false), any::<bool>())
        .prop_flat_map(|(exchange, into_request)| {
            deviation(into_request).prop_map(move |dev| (exchange.clone(), dev, into_request))
        })
        .prop_map(|(mut exchange, dev, into_request)| {
            if into_request {
                exchange.request_opts = inject(&mut exchange.request, dev);
            } else {
                // A response that gains a body must not answer HEAD.
                if let Some(method) = exchange.request.method() {
                    if method == b"HEAD" {
                        exchange.request.start =
                            support::Message::request("GET", "/", exchange.request.version).start;
                    }
                }
                exchange.response_opts = inject(&mut exchange.response, dev);
            }
            (exchange, dev, into_request)
        })
        .boxed()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// **Feature: mitm-logger-wire-http1, Property 10: Tolerated deviations are
    /// reported as anomalies that preserve the original bytes, and parsing continues**
    ///
    /// **Validates: Requirements 1.11, 2.11, 2.13**
    #[test]
    fn one_deviation_is_one_anomaly_and_parsing_continues(
        (exchange, dev, into_request) in injected(),
    ) {
        let (msg, opts, direction) = if into_request {
            (&exchange.request, &exchange.request_opts, C2S)
        } else {
            (&exchange.response, &exchange.response_opts, S2C)
        };
        let wire = write_message(msg, opts);
        prop_assert_eq!(wire.marks.len(), 1);
        let mark = wire.marks[0];
        // Interim responses precede the final response in the server stream.
        let base: u64 = if into_request {
            0
        } else {
            exchange
                .interims
                .iter()
                .map(|(m, o)| write_message(m, o).bytes.len() as u64)
                .sum()
        };
        prop_assert_eq!(mark.kind, dev.kind());

        let conversation = Conversation::single(exchange.clone());
        let rendered = render(&conversation);
        // No `end` yet: the direction must still be Active after the deviation.
        let run = run_steps(&whole_steps(&rendered.client, &rendered.server, false), &[]);

        // Exactly one anomaly, of the injected kind, at the first deviating byte.
        let found = anomalies(&run.events, direction);
        prop_assert_eq!(found, vec![(dev.kind(), base + mark.offset)]);
        let other = if into_request { S2C } else { C2S };
        prop_assert!(anomalies(&run.events, other).is_empty());

        // Parsing continued and no error was reported.
        prop_assert!(!run.events.iter().any(|e| matches!(e, Event::Error(_))));
        prop_assert_eq!(run.parser.state(C2S), DirectionState::Active);
        prop_assert_eq!(run.parser.state(S2C), DirectionState::Active);

        // The head and body events equal the model's, which carries the field or
        // line with the deviation's bytes exactly as received.
        let (want_client, want_server) = (
            canonical(&rendered.expected_client),
            canonical(&rendered.expected_server),
        );
        let (got_client, got_server) = support::canonical_by_direction(&run.events);
        prop_assert_eq!(got_client, want_client);
        prop_assert_eq!(got_server, want_server);
    }

    /// **Feature: mitm-logger-wire-http1, Property 10: Tolerated deviations are
    /// reported as anomalies that preserve the original bytes, and parsing continues**
    ///
    /// `Content-Length : n` and `Transfer-Encoding : chunked` on a message with a
    /// body: one anomaly at the whitespace, the framing the field names, the
    /// field bytes as received, and the same events for any split of the input.
    ///
    /// **Validates: Requirements 1.11, 2.11, 2.13**
    #[test]
    fn whitespace_before_a_framing_colon_still_frames_the_body_for_any_split(
        base in exchange(false, false),
        into_request in any::<bool>(),
        client_cuts in cuts(),
        server_cuts in cuts(),
        pick in order(),
    ) {
        let mut exchange = base;
        let direction = if into_request {
            exchange.request_opts = inject(&mut exchange.request, Deviation::WhitespaceBeforeFramingColon);
            C2S
        } else {
            if exchange.request.method().is_some_and(|m| m == b"HEAD") {
                exchange.request.start =
                    support::Message::request("GET", "/", exchange.request.version).start;
            }
            exchange.response_opts = inject(&mut exchange.response, Deviation::WhitespaceBeforeFramingColon);
            S2C
        };
        let rendered = render(&Conversation::single(exchange));

        let whole = run_steps(&whole_steps(&rendered.client, &rendered.server, false), &BOTH);
        let split = run_split(&rendered.client, &rendered.server, &client_cuts, &server_cuts, &pick);

        // The split run equals the whole run, and the whole run equals the model:
        // one anomaly, the framing the field names, and the field as received.
        let (whole_client, whole_server) = canonical_by_direction(&whole.events);
        let (split_client, split_server) = canonical_by_direction(&split.events);
        prop_assert_eq!(&split_client, &whole_client);
        prop_assert_eq!(&split_server, &whole_server);
        prop_assert_eq!(&whole_client, &canonical(&rendered.expected_client));
        prop_assert_eq!(&whole_server, &canonical(&rendered.expected_server));

        for run in [&whole, &split] {
            let found = anomalies(&run.events, direction);
            prop_assert_eq!(found.len(), 1);
            prop_assert_eq!(found[0].0, mitm_http1::AnomalyKind::WhitespaceBeforeColon);
            prop_assert!(!run.events.iter().any(|e| matches!(e, Event::Error(_))));
        }
    }
}
