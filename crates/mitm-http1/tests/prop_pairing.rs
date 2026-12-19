//! Feature: mitm-logger-wire-http1, Property 3: Pipelined responses pair with their requests in order
//!
//! For any sequence of N valid requests sent back to back on `ClientToServer`
//! before any response arrives, and N valid final responses sent back to back on
//! `ServerToClient`, the k-th `ResponseHead` has the same ordinal as the k-th
//! `RequestHead`. The `Upgrade` or `Tunnel` event, which follows the last
//! `ResponseHead`, carries that response's ordinal.
//!
//! **Validates: Requirements 2.5**

mod support;

use mitm_http1::Event;
use proptest::prelude::*;
use support::{BOTH, C2S, Ending, S2C, Step, conversation, cuts, render, run_steps, split_bytes};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// **Feature: mitm-logger-wire-http1, Property 3: Pipelined responses pair with their requests in order**
    ///
    /// **Validates: Requirements 2.5**
    #[test]
    fn pipelined_responses_pair_in_order(
        conv in conversation(true),
        server_cuts in cuts(),
    ) {
        let rendered = render(&conv);
        let n = conv.exchanges.len();

        // Every request first, in one call; the responses follow in arbitrary pieces.
        let mut steps = vec![Step { direction: C2S, data: rendered.client.clone() }];
        steps.extend(
            split_bytes(&rendered.server, &server_cuts)
                .into_iter()
                .map(|data| Step { direction: S2C, data }),
        );
        let run = run_steps(&steps, &BOTH);

        let request_ordinals: Vec<u64> = run
            .events
            .iter()
            .filter_map(|e| match e {
                Event::RequestHead(head) => Some(head.ordinal),
                _ => None,
            })
            .collect();
        let response_ordinals: Vec<u64> = run
            .events
            .iter()
            .filter_map(|e| match e {
                Event::ResponseHead(head) => Some(head.ordinal),
                _ => None,
            })
            .collect();
        let switch_ordinals: Vec<u64> = run
            .events
            .iter()
            .filter_map(|e| match e {
                Event::Upgrade(u) => Some(u.ordinal),
                Event::Tunnel(t) => Some(t.ordinal),
                _ => None,
            })
            .collect();

        prop_assert_eq!(request_ordinals.len(), n);
        prop_assert_eq!(response_ordinals.len(), n);
        for k in 0..n {
            prop_assert_eq!(request_ordinals[k], k as u64);
            prop_assert_eq!(response_ordinals[k], request_ordinals[k]);
        }
        if conv.ending == Ending::Close {
            prop_assert!(switch_ordinals.is_empty());
        } else {
            prop_assert_eq!(switch_ordinals, vec![(n - 1) as u64]);
        }

        // Interim responses carry the ordinal of the request they answer, so the
        // server direction's ordinals never decrease.
        let mut previous = 0;
        for event in run.events.iter().filter(|e| e.direction() == S2C) {
            let ordinal = match event {
                Event::ResponseHead(h) => h.ordinal,
                Event::Interim(h) => h.ordinal,
                Event::Upgrade(u) => u.ordinal,
                Event::Tunnel(t) => t.ordinal,
                _ => continue,
            };
            prop_assert!(ordinal >= previous);
            previous = ordinal;
        }
    }
}
