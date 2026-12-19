//! Feature: mitm-logger-wire-http1, Property 1: Split invariance
//!
//! For any valid two-direction byte stream and any way of splitting each
//! direction's bytes into non-empty slices, the canonical events equal those
//! produced by feeding each direction's bytes as a single slice.
//!
//! **Validates: Requirements 1.1, 3.1**

mod support;

use proptest::prelude::*;
use support::{
    BOTH, canonical, canonical_by_direction, conversation, cuts, order, render, run_split,
    run_steps, whole_steps,
};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// **Feature: mitm-logger-wire-http1, Property 1: Split invariance**
    ///
    /// **Validates: Requirements 1.1, 3.1**
    #[test]
    fn split_input_gives_the_same_canonical_events(
        conv in conversation(true),
        client_cuts in cuts(),
        server_cuts in cuts(),
        pick in order(),
    ) {
        let rendered = render(&conv);

        let whole = run_steps(&whole_steps(&rendered.client, &rendered.server, false), &BOTH);
        let split = run_split(&rendered.client, &rendered.server, &client_cuts, &server_cuts, &pick);

        let (whole_client, whole_server) = canonical_by_direction(&whole.events);
        let (split_client, split_server) = canonical_by_direction(&split.events);
        prop_assert_eq!(&split_client, &whole_client);
        prop_assert_eq!(&split_server, &whole_server);

        // The whole-slice run is itself the model's expectation, so split input
        // cannot agree with a wrong baseline.
        prop_assert_eq!(&whole_client, &canonical(&rendered.expected_client));
        prop_assert_eq!(&whole_server, &canonical(&rendered.expected_server));
    }
}
