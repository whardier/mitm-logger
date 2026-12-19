//! Property 4: Unusable CA states are rejected without modification.
//!
//! **Validates: Requirements 3.4**

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mitm_ca::{CaError, CaPaths, init_ca, load_ca};
use mitm_ports::{FileSystem, WritableFile};
use mitm_testkit::{FakeClock, MemFs, Op};
use proptest::prelude::*;

const T0: u64 = 1_700_000_000;
const DAY: u64 = 86_400;
const YEAR: u64 = 365 * DAY;

const MUTATING: [Op; 6] = [
    Op::CreateDirAll,
    Op::CreateNew,
    Op::LinkNoReplace,
    Op::RemoveFile,
    Op::SyncDir,
    Op::Write,
];

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime")
}

/// Two independent valid CAs as (key PEM, certificate PEM), generated once through the
/// public `init_ca` on an in-memory file system.
fn fixtures() -> &'static [(Vec<u8>, Vec<u8>); 2] {
    static FIXTURES: OnceLock<[(Vec<u8>, Vec<u8>); 2]> = OnceLock::new();
    FIXTURES.get_or_init(|| {
        let rt = runtime();
        let make = || {
            rt.block_on(async {
                let fs = MemFs::new();
                let paths = CaPaths::new("/fixture");
                let clock = FakeClock::new(at(T0));
                init_ca(&fs, &clock, &paths).await.expect("init");
                (
                    fs.contents(&paths.key_file).expect("key"),
                    fs.contents(&paths.cert_file).expect("cert"),
                )
            })
        };
        [make(), make()]
    })
}

async fn put(fs: &MemFs, path: &Path, mode: u32, bytes: &[u8]) {
    let mut file = fs.create_new(path, mode).await.expect("create");
    file.write_all(bytes).await.expect("write");
    file.sync_all().await.expect("sync");
}

#[derive(Debug, Clone)]
enum Scenario {
    Empty { dir_exists: bool },
    OnlyKey,
    OnlyCert,
    GarbageKey(Vec<u8>),
    GarbageCert(Vec<u8>),
    Mismatch,
    Expired { seconds_late: u64 },
    NotYetValid { seconds_early: u64 },
}

fn garbage() -> impl Strategy<Value = Vec<u8>> {
    proptest::collection::vec(any::<u8>(), 0..256).prop_filter("not PEM", |bytes| {
        !bytes.windows(5).any(|window| window == b"-----")
    })
}

fn scenario() -> impl Strategy<Value = Scenario> {
    prop_oneof![
        any::<bool>().prop_map(|dir_exists| Scenario::Empty { dir_exists }),
        Just(Scenario::OnlyKey),
        Just(Scenario::OnlyCert),
        garbage().prop_map(Scenario::GarbageKey),
        garbage().prop_map(Scenario::GarbageCert),
        Just(Scenario::Mismatch),
        // The certificate is valid from T0 for ten calendar years (at most 3653 days).
        (3654 * DAY..40 * YEAR).prop_map(|seconds_late| Scenario::Expired { seconds_late }),
        (1..=(T0 - 1)).prop_map(|seconds_early| Scenario::NotYetValid { seconds_early }),
    ]
}

/// Everything observable about the CA directory.
type Snapshot = Vec<(PathBuf, Option<Vec<u8>>, Option<u32>)>;

fn snapshot(fs: &MemFs, paths: &CaPaths) -> Snapshot {
    [&paths.dir, &paths.key_file, &paths.cert_file]
        .into_iter()
        .map(|path| (path.clone(), fs.contents(path), fs.mode(path)))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn unusable_states_are_rejected_without_modification(
        scenario in scenario(),
        dir_id in 0u32..1_000_000,
        key_mode in prop_oneof![Just(0o600u32), Just(0o400u32), Just(0o200u32), Just(0u32)],
        cert_mode in prop_oneof![Just(0o644u32), Just(0o600u32), Just(0o444u32)],
    ) {
        let [(key_a, cert_a), (key_b, _)] = fixtures();
        let dir = format!("/ca-{dir_id}");
        let paths = CaPaths::new(&dir);
        let fs = MemFs::new();
        let mut clock_time = at(T0 + DAY);

        let outcome = runtime().block_on(async {
            let seed_dir = !matches!(scenario, Scenario::Empty { dir_exists: false });
            if seed_dir {
                fs.create_dir_all(&paths.dir, 0o700).await.expect("dir");
            }
            match &scenario {
                Scenario::Empty { .. } => {}
                Scenario::OnlyKey => put(&fs, &paths.key_file, key_mode, key_a).await,
                Scenario::OnlyCert => put(&fs, &paths.cert_file, cert_mode, cert_a).await,
                Scenario::GarbageKey(bytes) => {
                    put(&fs, &paths.key_file, key_mode, bytes).await;
                    put(&fs, &paths.cert_file, cert_mode, cert_a).await;
                }
                Scenario::GarbageCert(bytes) => {
                    put(&fs, &paths.key_file, key_mode, key_a).await;
                    put(&fs, &paths.cert_file, cert_mode, bytes).await;
                }
                Scenario::Mismatch => {
                    put(&fs, &paths.key_file, key_mode, key_b).await;
                    put(&fs, &paths.cert_file, cert_mode, cert_a).await;
                }
                Scenario::Expired { seconds_late } => {
                    clock_time = at(T0 + seconds_late);
                    put(&fs, &paths.key_file, key_mode, key_a).await;
                    put(&fs, &paths.cert_file, cert_mode, cert_a).await;
                }
                Scenario::NotYetValid { seconds_early } => {
                    clock_time = at(T0 - seconds_early);
                    put(&fs, &paths.key_file, key_mode, key_a).await;
                    put(&fs, &paths.cert_file, cert_mode, cert_a).await;
                }
            }

            let before = snapshot(&fs, &paths);
            let calls_before = fs.ops().len();
            let clock = FakeClock::new(clock_time);
            let result = load_ca(&fs, &clock, &paths).await;
            let after = snapshot(&fs, &paths);
            let mutating = fs.ops().into_iter().skip(calls_before)
                .filter(|op| MUTATING.contains(op))
                .count();
            (before, after, mutating, result)
        });
        let (before, after, mutating, result) = outcome;

        prop_assert_eq!(&before, &after, "directory state changed");
        prop_assert_eq!(mutating, 0, "load_ca called a mutating Port method");

        let error = match result {
            Ok(_) => return Err(TestCaseError::fail("load_ca accepted an unusable CA")),
            Err(error) => error,
        };
        let message = error.to_string();
        prop_assert!(message.contains(&dir), "message does not name the CA path: {}", message);

        match (&scenario, &error) {
            (Scenario::Empty { dir_exists }, CaError::Missing { path }) => {
                prop_assert_eq!(path, &paths.dir);
                prop_assert!(message.contains("mitm-logger ca init"));
                prop_assert!(!fs.exists(&paths.key_file) && !fs.exists(&paths.cert_file));
                prop_assert_eq!(fs.exists(&paths.dir), *dir_exists);
            }
            (Scenario::OnlyKey, CaError::Incomplete { present, absent }) => {
                prop_assert_eq!(present, &paths.key_file);
                prop_assert_eq!(absent, &paths.cert_file);
            }
            (Scenario::OnlyCert, CaError::Incomplete { present, absent }) => {
                prop_assert_eq!(present, &paths.cert_file);
                prop_assert_eq!(absent, &paths.key_file);
            }
            (Scenario::GarbageKey(_), CaError::Unparsable { path, .. }) => {
                prop_assert_eq!(path, &paths.key_file);
            }
            (Scenario::GarbageCert(_), CaError::Unparsable { path, .. }) => {
                prop_assert_eq!(path, &paths.cert_file);
            }
            (Scenario::Mismatch, CaError::KeyMismatch { .. }) => {}
            (
                Scenario::Expired { .. } | Scenario::NotYetValid { .. },
                CaError::NotValidNow { cert_file, .. },
            ) => {
                prop_assert_eq!(cert_file, &paths.cert_file);
            }
            (scenario, error) => {
                return Err(TestCaseError::fail(format!(
                    "wrong error for {scenario:?}: {error:?}"
                )));
            }
        }
        // Only the Missing state may mention the init command.
        if !matches!(error, CaError::Missing { .. }) {
            prop_assert!(!message.contains("ca init"));
        }
    }
}
