//! Property test for interleaving invariance of `Parser`.
//!
//! **Feature: mitm-logger-wire-http1, Property 2: Interleaving invariance**
//!
//! For any valid two-direction byte stream and any interleaving of the `push` calls
//! of the two directions (each direction's bytes in order and split arbitrarily),
//! the canonical events of each direction taken separately equal those of that
//! direction when the other direction's bytes arrive as one call before any of its
//! own calls. Response heads depend on the request that they answer, so an
//! interleaving that delivers a response before its request must defer, not change,
//! the events.
//!
//! **Validates: Requirements 1.10, 3.1**

mod support;

use proptest::prelude::*;
use support::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn interleaving_does_not_change_per_direction_events(
        conversation in conversation(true),
        client_cuts in cuts(),
        server_cuts in cuts(),
        order in order(),
    ) {
        let rendered = render(&conversation);

        let mixed = run_split(
            &rendered.client,
            &rendered.server,
            &client_cuts,
            &server_cuts,
            &order,
        );
        let (mixed_client, mixed_server) = canonical_by_direction(&mixed.events);

        // Client direction: the server's bytes arrive whole, first.
        let server_first = run_steps(
            &whole_steps(&rendered.client, &rendered.server, true),
            &BOTH,
        );
        let (reference_client, _) = canonical_by_direction(&server_first.events);

        // Server direction: the client's bytes arrive whole, first.
        let client_first = run_steps(
            &whole_steps(&rendered.client, &rendered.server, false),
            &BOTH,
        );
        let (_, reference_server) = canonical_by_direction(&client_first.events);

        prop_assert_eq!(mixed_client, reference_client);
        prop_assert_eq!(mixed_server, reference_server);
    }

    /// Responses delivered before any request byte: heads must be deferred.
    #[test]
    fn responses_before_requests_defer_without_changing_events(
        conversation in conversation(true),
        client_cuts in cuts(),
        server_cuts in cuts(),
    ) {
        let rendered = render(&conversation);

        let steps = interleave(
            split_bytes(&rendered.client, &client_cuts),
            split_bytes(&rendered.server, &server_cuts),
            &[false; 96],
        );
        let server_leading = run_steps(&steps, &BOTH);
        let (got_client, got_server) = canonical_by_direction(&server_leading.events);

        let reference = run_steps(
            &whole_steps(&rendered.client, &rendered.server, false),
            &BOTH,
        );
        let (want_client, want_server) = canonical_by_direction(&reference.events);

        prop_assert_eq!(got_client, want_client);
        prop_assert_eq!(got_server, want_server);
    }
}
