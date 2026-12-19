//! Property 3: Loading a CA preserves files and fingerprint.
//!
//! **Validates: Requirements 3.3**

use std::time::{Duration, UNIX_EPOCH};

use mitm_ca::{CaFingerprint, CaPaths, init_ca, load_ca};
use mitm_testkit::{FakeClock, MemFs, Op};
use proptest::prelude::*;

/// Ten years of 365 days: always inside the certificate's validity window, which is ten
/// calendar years (at least 3652 days).
const MAX_OFFSET_SECONDS: u64 = 3650 * 86_400;

/// Every Port method that changes the filesystem.
const MUTATING: [Op; 6] = [
    Op::CreateDirAll,
    Op::CreateNew,
    Op::LinkNoReplace,
    Op::RemoveFile,
    Op::SyncDir,
    Op::Write,
];

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn load_preserves_files_and_fingerprint(
        generated_at in 1_000_000_000u64..2_500_000_000u64,
        offset in 0u64..=MAX_OFFSET_SECONDS,
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let fs = MemFs::new();
            let paths = CaPaths::new("/state/ca");
            let init_clock = FakeClock::new(UNIX_EPOCH + Duration::from_secs(generated_at));
            let created = init_ca(&fs, &init_clock, &paths).await.expect("init");

            let key_bytes = fs.contents(&paths.key_file);
            let cert_bytes = fs.contents(&paths.cert_file);
            let key_mode = fs.mode(&paths.key_file);
            let cert_mode = fs.mode(&paths.cert_file);
            let calls_before = fs.ops().len();

            let load_clock =
                FakeClock::new(UNIX_EPOCH + Duration::from_secs(generated_at + offset));
            let loaded = load_ca(&fs, &load_clock, &paths).await.expect("load");

            prop_assert_eq!(loaded.fingerprint, created);
            prop_assert_eq!(CaFingerprint::from_der(&loaded.cert_der), created);
            prop_assert_eq!(fs.contents(&paths.key_file), key_bytes);
            prop_assert_eq!(fs.contents(&paths.cert_file), cert_bytes);
            prop_assert_eq!(fs.mode(&paths.key_file), key_mode);
            prop_assert_eq!(fs.mode(&paths.cert_file), cert_mode);
            for op in fs.ops().into_iter().skip(calls_before) {
                prop_assert!(!MUTATING.contains(&op), "load_ca called {:?}", op);
            }
            Ok(())
        })?;
    }
}
