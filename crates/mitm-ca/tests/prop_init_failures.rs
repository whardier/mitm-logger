//! Property 6: A failed init leaves no partial CA.
//!
//! **Validates: Requirements 3.9**

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use mitm_ca::{CA_CERT_FILE_NAME, CA_KEY_FILE_NAME, CaError, CaPaths, init_ca};
use mitm_ports::{FileSystem, WritableFile};
use mitm_testkit::{FakeClock, MemFs, Op};
use proptest::prelude::*;

const CA_DIR: &str = "/state/ca";

const OPERATIONS: [Op; 8] = [
    Op::CreateDirAll,
    Op::CreateNew,
    Op::Metadata,
    Op::LinkNoReplace,
    Op::RemoveFile,
    Op::SyncDir,
    Op::Write,
    Op::SyncAll,
];

/// Names that never collide with the files `init_ca` creates or checks.
const BYSTANDER_NAMES: [&str; 3] = ["notes.txt", "other.pem", ".ca-key.pem.tmp.0"];

fn operation() -> impl Strategy<Value = Op> {
    proptest::sample::select(OPERATIONS.to_vec())
}

/// Bystander files that exist before the call: (name index, mode, contents).
fn bystanders() -> impl Strategy<Value = Vec<(usize, u32, Vec<u8>)>> {
    proptest::collection::vec(
        (
            0..BYSTANDER_NAMES.len(),
            proptest::sample::select(vec![0o600u32, 0o644, 0o755]),
            proptest::collection::vec(any::<u8>(), 0..64),
        ),
        0..=3,
    )
}

fn snapshot(fs: &MemFs, files: &[PathBuf]) -> BTreeMap<PathBuf, (Option<u32>, Option<Vec<u8>>)> {
    files
        .iter()
        .map(|path| (path.clone(), (fs.mode(path), fs.contents(path))))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn failed_init_leaves_no_partial_ca(
        op in operation(),
        nth in 1usize..=4,
        dir_exists in any::<bool>(),
        extras in bystanders(),
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let fs = MemFs::new();
            let clock = FakeClock::new(UNIX_EPOCH + Duration::from_secs(1_700_000_000));
            let paths = CaPaths::new(CA_DIR);

            let mut existing = Vec::new();
            if dir_exists || !extras.is_empty() {
                fs.create_dir_all(&paths.dir, 0o700).await.expect("dir");
                for (index, mode, bytes) in &extras {
                    let file = paths.dir.join(BYSTANDER_NAMES[*index]);
                    // Duplicate names in the generated list collapse to the first.
                    if let Ok(mut handle) = fs.create_new(&file, *mode).await {
                        handle.write_all(bytes).await.expect("write");
                        existing.push(file);
                    }
                }
            }
            let before = snapshot(&fs, &existing);
            let calls_before = fs.calls().iter().filter(|c| c.op == op).count();

            fs.fail_on(op, calls_before + nth);
            let result = init_ca(&fs, &clock, &paths).await;
            let fired = fs.calls().iter().filter(|c| c.op == op).count() >= calls_before + nth;

            if !fired {
                prop_assert!(result.is_ok(), "{op:?} #{nth} did not fire but init failed");
                return Ok(());
            }

            let error = result.expect_err("injected failure must surface");
            prop_assert!(
                matches!(&error, CaError::Persist { dir, .. } if *dir == paths.dir),
                "{op:?} #{nth}: {error}"
            );
            prop_assert!(error.to_string().contains(CA_DIR), "{error}");

            // No final file and no temporary file remains.
            prop_assert!(!fs.exists(&paths.key_file), "key file left behind");
            prop_assert!(!fs.exists(&paths.cert_file), "certificate file left behind");
            let pid = std::process::id();
            for name in [CA_KEY_FILE_NAME, CA_CERT_FILE_NAME] {
                let tmp = paths.dir.join(format!(".{name}.tmp.{pid}"));
                prop_assert!(!fs.exists(&tmp), "temporary file left behind: {tmp:?}");
            }

            // Files that existed before are neither replaced nor modified.
            prop_assert_eq!(snapshot(&fs, &existing), before);
            Ok(())
        })?;
    }
}
