//! Feature: mitm-logger-wire-http1, Property 10: Tolerated deviations are reported
//! as anomalies that preserve the original bytes, and parsing continues
//!
//! For any valid message into which exactly one tolerated deviation has been
//! injected, the parser emits exactly one `Anomaly` event with the matching kind and
//! an offset at the first byte of the deviation, the direction stays `Active`, and
//! the head event that follows carries the field or line exactly as received.
//!
//! **Validates: Requirements 1.11, 2.11, 2.13**

mod support;

use mitm_http1::{Direction, DirectionState, Event};
use proptest::prelude::*;
use support::{
    C2S, Conversation, Deviation, Exchange, S2C, canonical, deviation, exchange, inject, render,
    run_steps, whole_steps, write_message,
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
}
