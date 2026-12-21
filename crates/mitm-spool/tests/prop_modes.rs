//! Property 5: Directory and file modes.
//!
//! Feature: mitm-logger-spool, Property 5. For any landing sequence over directories that are
//! partly pre-created with arbitrary modes, and with another writer creating a directory between
//! two calls, every directory the writer creates has mode 0700 and every pre-existing directory
//! keeps its mode. A concurrently created directory is treated as existing. Every Batch_File,
//! Spill_File, and Payload_File has mode 0600 in the Tmp_Area and in the Ready_Area.
//!
//! The directories that a workload needs are found by running it once on an empty Spool. A
//! random subset of them is then created with arbitrary modes, and the workload runs again
//! on that tree. A `MemFs::on_call` hook creates further directories just before some of the
//! writer's `create_dir` calls, with arbitrary modes, and checks the modes of the Staging_Files
//! in the Tmp_Area before every call.
//!
//! **Validates: Requirements 1.18, 1.19, 8.2**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use mitm_ports::FileSystem;
use mitm_testkit::{MemFs, Op};
use proptest::prelude::*;

mod support;

use support::workload::{self, Step, Workload};

/// The mode of a directory that the writer creates.
const WRITER_DIR_MODE: u32 = 0o700;
/// The mode of every Batch_File, Spill_File, and Payload_File.
const FILE_MODE: u32 = 0o600;

/// Polls a future of `MemFs`, which never waits, to its output.
fn block_on<F: Future>(future: F) -> Option<F::Output> {
    let mut future = std::pin::pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut context) {
        Poll::Ready(output) => Some(output),
        Poll::Pending => None,
    }
}

fn spool() -> PathBuf {
    PathBuf::from(workload::SPOOL)
}

fn ready() -> PathBuf {
    spool().join("ready")
}

fn tmp() -> PathBuf {
    spool().join("tmp")
}

/// True for a path that holds file bytes, as opposed to a directory.
fn is_file(fs: &MemFs, path: &Path) -> bool {
    fs.contents(path).is_some()
}

/// True for a Staging_File that the property constrains: a Batch_File or a Spill_File.
fn is_constrained_staging(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("batch_") || name.starts_with("spill_"))
}

/// What the hook observes and decides, shared with the test body.
#[derive(Debug, Default)]
struct Hooked {
    /// The number of `create_dir` calls under the Ready_Area seen so far.
    ordinal: usize,
    /// The directories that the hook created, with their modes.
    injected: BTreeMap<PathBuf, u32>,
    /// Staging_Files seen with a mode other than 0600.
    bad_staging: Vec<(PathBuf, u32)>,
}

/// Installs the hook: before the `create_dir` call number `n` under the Ready_Area, when
/// `inject[n % inject.len()]` holds a mode, creates that directory with it, as another writer or
/// a Consumer would. Before every call it checks the Batch_Files and Spill_Files in the Tmp_Area.
fn install_hook(fs: &MemFs, inject: Vec<Option<u32>>) -> Arc<Mutex<Hooked>> {
    let shared = Arc::new(Mutex::new(Hooked::default()));
    let state = Arc::clone(&shared);
    let hooked_fs = fs.clone();
    // Set while the hook itself calls the filesystem. That call runs the hook again, which must
    // return before it takes the lock that the outer run still holds.
    let busy = Arc::new(AtomicBool::new(false));
    fs.on_call(move |call| {
        if busy.load(Ordering::SeqCst) {
            return;
        }
        let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        for path in hooked_fs.entries(&tmp()) {
            if is_file(&hooked_fs, &path)
                && is_constrained_staging(&path)
                && let Some(mode) = hooked_fs.mode(&path)
                && mode != FILE_MODE
            {
                guard.bad_staging.push((path, mode));
            }
        }
        if call.op == Op::CreateDir && call.path.starts_with(ready()) {
            let ordinal = guard.ordinal;
            guard.ordinal += 1;
            let chosen = inject.get(ordinal % inject.len().max(1)).copied().flatten();
            if let Some(mode) = chosen
                && !hooked_fs.exists(&call.path)
            {
                busy.store(true, Ordering::SeqCst);
                let created = block_on(hooked_fs.create_dir(&call.path, mode));
                busy.store(false, Ordering::SeqCst);
                if matches!(created, Some(Ok(()))) {
                    guard.injected.insert(call.path.clone(), mode);
                }
            }
        }
    });
    shared
}

/// The directories and files under `root`, as (directories, files).
fn tree(fs: &MemFs, root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (files, dirs): (Vec<PathBuf>, Vec<PathBuf>) = fs
        .entries(root)
        .into_iter()
        .partition(|path| is_file(fs, path));
    (dirs, files)
}

fn mode_strategy() -> impl Strategy<Value = u32> {
    prop_oneof![
        3 => Just(0o755u32),
        2 => Just(0o700u32),
        1 => Just(0o777u32),
        1 => Just(0o500u32),
        3 => 0u32..=0o777,
    ]
}

fn step_strategy() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => (0usize..3, prop::collection::vec(any::<u8>(), 0..=130))
            .prop_map(|(host, body)| Step::Exchange { host, body }),
        2 => (0usize..3).prop_map(|host| Step::SessionClose { host }),
        3 => prop_oneof![
                Just(0u64),
                1u64..=120,
                3_000u64..=4_000,
                80_000u64..=90_000,
                0u64..=3_000_000,
            ]
            .prop_map(|secs| Step::Advance(Duration::from_secs(secs))),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Feature: mitm-logger-spool, Property 5: Directory and file modes.
    ///
    /// **Validates: Requirements 1.18, 1.19, 8.2**
    #[test]
    fn directories_and_files_have_the_required_modes(
        mut steps in prop::collection::vec(step_strategy(), 1..=14),
        compression in prop::bool::ANY,
        record_limit in 1u32..=3,
        pre_created in prop::collection::vec(prop::option::of(mode_strategy()), 24),
        inject in prop::collection::vec(prop::option::of(mode_strategy()), 1..=6),
    ) {
        steps.push(Step::Shutdown);
        let mut config = workload::config(compression);
        config.batch_record_limit = record_limit;
        let workload = Workload { config, steps };

        // The baseline: the directories and files of the workload on an empty Spool.
        let baseline = workload::run(&workload, None);
        prop_assert_eq!(baseline.start_error.as_deref(), None);
        let (baseline_dirs, baseline_files) = tree(&baseline.fs, &ready());

        // A Spool whose Ready_Area is partly created, each chosen directory with its own mode.
        let fs = MemFs::new();
        let mut before: BTreeMap<PathBuf, u32> = BTreeMap::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        runtime.block_on(async {
            fs.create_dir_all(&ready(), WRITER_DIR_MODE).await.expect("the ready directory");
            for (dir, mode) in baseline_dirs.iter().zip(pre_created.iter().cycle()) {
                if let Some(mode) = mode {
                    // A parent that was not chosen is created by this call with the same mode.
                    fs.create_dir_all(dir, *mode).await.expect("a pre-created directory");
                }
            }
        });
        for path in fs.entries(&spool()) {
            if let Some(mode) = fs.mode(&path) {
                before.insert(path, mode);
            }
        }

        let hooked = install_hook(&fs, inject);
        let outcome = workload::run_on(
            fs.clone(),
            workload::new_clock(),
            &workload,
            1,
            workload::FIRST_PID,
        );
        prop_assert_eq!(outcome.start_error.as_deref(), None);

        let hooked = hooked.lock().unwrap_or_else(PoisonError::into_inner);

        // Requirement 1 criterion 19: no Batch_File or Spill_File ever had another mode.
        prop_assert!(hooked.bad_staging.is_empty(), "{:?}", hooked.bad_staging);

        // The writer landed everything the clean run landed, through the existing directories.
        let (dirs, files) = tree(&fs, &ready());
        prop_assert_eq!(files.len(), baseline_files.len());
        for dir in &baseline_dirs {
            prop_assert!(dirs.contains(dir), "missing directory {}", dir.display());
        }

        // Requirement 1 criterion 18: each directory is a pre-existing one, a concurrently created
        // one, or one the writer created with mode 0700.
        for dir in fs.entries(&spool()).into_iter().filter(|path| !is_file(&fs, path)) {
            let actual = fs.mode(&dir);
            let expected = before
                .get(&dir)
                .or_else(|| hooked.injected.get(&dir))
                .copied()
                .unwrap_or(WRITER_DIR_MODE);
            prop_assert_eq!(actual, Some(expected), "{}", dir.display());
        }
        for (dir, mode) in &hooked.injected {
            // A concurrently created directory is treated as existing: it kept its mode and the
            // landing went on, which the file count above shows.
            prop_assert_eq!(fs.mode(dir), Some(*mode), "{}", dir.display());
        }

        // Requirement 1 criterion 19 and Requirement 8 criterion 2: Batch_Files and Payload_Files
        // keep mode 0600 through the move into the Ready_Area, and nothing is left in the Tmp_Area
        // after a shutdown.
        for file in &files {
            prop_assert_eq!(fs.mode(file), Some(FILE_MODE), "{}", file.display());
        }
        for file in fs.entries(&tmp()).iter().filter(|path| is_file(&fs, path)) {
            if is_constrained_staging(file) {
                prop_assert_eq!(fs.mode(file), Some(FILE_MODE), "{}", file.display());
            }
        }
    }
}
