//! Property 8: PEM export round-trips and carries no key material.
//!
//! **Validates: Requirements 4.2**

use std::time::{Duration, UNIX_EPOCH};

use mitm_ca::{CaPaths, export_pem, init_ca, load_ca};
use mitm_testkit::{FakeClock, MemFs};
use proptest::prelude::*;

/// Removes every whitespace character, so line wrapping cannot hide a match.
fn squeeze(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn pem_export_round_trips_without_key_material(
        generated_at in 1_000_000_000u64..2_500_000_000u64,
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let fs = MemFs::new();
            let paths = CaPaths::new("/state/ca");
            let clock = FakeClock::new(UNIX_EPOCH + Duration::from_secs(generated_at));
            init_ca(&fs, &clock, &paths).await.expect("init");
            let loaded = load_ca(&fs, &clock, &paths).await.expect("load");

            let text = export_pem(&loaded);
            let decoded = pem::parse(&text).expect("exported text is valid PEM");
            prop_assert_eq!(decoded.tag(), "CERTIFICATE");
            prop_assert_eq!(decoded.contents(), loaded.cert_der.as_slice());

            prop_assert!(!text.contains("PRIVATE KEY"));

            let key_bytes = fs.contents(&paths.key_file).expect("key file exists");
            let key_text = String::from_utf8_lossy(&key_bytes).into_owned();
            prop_assert!(!text.contains(key_text.as_str()));

            let key_body: String = squeeze(&key_text)
                .replace("-----BEGINPRIVATEKEY-----", "")
                .replace("-----ENDPRIVATEKEY-----", "");
            prop_assert!(!key_body.is_empty());
            prop_assert!(!squeeze(&text).contains(key_body.as_str()));
            Ok(())
        })?;
    }
}
