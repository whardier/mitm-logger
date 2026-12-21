//! Properties 6 and 7: staging before landing, and landed files never touched again.
//!
//! Feature: mitm-logger-spool, Properties 6 and 7. Each case runs a random workload on a
//! `MemFs` with a call hook, then reads the call log, the final tree, and the Landing_Manifest
//! contents that the hook saw at each rename into the Ready_Area.
//!
//! Property 6 (task 11.3): every Ready_Area file got there through one `rename_no_replace`
//! from a file directly in the Tmp_Area, never through `create_new`, `link_no_replace`, or
//! `write_all`. Before a Batch_File's rename the log shows its last `write_all` and then its
//! `sync_all`, the rename and directory flush of every Payload_File it references, and its
//! manifest line. Every Staging_File is created directly in the Tmp_Area.
//!
//! Property 7 (task 11.4): after a Batch_File's rename, no call names it or a Payload_File it
//! references, no call removes a Ready_Area file, and no call renames out of the Ready_Area.
//! The `Port` has no directory removal, so a Ready_Area directory cannot be removed at all;
//! the test checks that every directory created for a landed file is still present.
//!
//! **Validates: Requirements 1.2, 2.1, 2.2, 7.1, 7.2, 8.5, 9.12, 10.5, 10.7** (Property 6)
//!
//! **Validates: Requirements 2.6, 2.7, 8.9** (Property 7)

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mitm_record::record::SessionBatching;
use mitm_spool::layout::{ReadyPath, parse_ready_path};
use mitm_testkit::{Call, MemFs, Op};
use proptest::prelude::*;

mod support;

use support::crash::{check_ready_area, files_under};
use support::workload::{self, Outcome, Step, Workload};

const CASES: u32 = 64;

fn step_strategy() -> impl Strategy<Value = Step> {
    prop_oneof![
        5 => (0usize..3, prop::collection::vec(any::<u8>(), 0..200))
            .prop_map(|(host, body)| Step::Exchange { host, body }),
        2 => (0usize..3).prop_map(|host| Step::SessionClose { host }),
        2 => (0u64..150).prop_map(|secs| Step::Advance(Duration::from_secs(secs))),
        1 => (0u64..5).prop_map(|secs| Step::AdvanceWall(Duration::from_secs(secs))),
        1 => (0u64..5).prop_map(|secs| Step::RewindWall(Duration::from_secs(secs))),
        1 => Just(Step::RotateJournal),
        1 => Just(Step::RenameJournal),
        1 => Just(Step::RemoveJournal),
    ]
}

/// What the call hook saw at one rename into the Ready_Area: the destination relative to the
/// Spool path, and every line of the Landing_Manifests that already named it.
#[derive(Debug, Clone)]
struct Snapshot {
    destination: String,
    manifest_lines: Vec<String>,
}

type Snapshots = Arc<Mutex<Vec<Snapshot>>>;

fn spool() -> &'static Path {
    Path::new(workload::SPOOL)
}

fn tmp_dir() -> PathBuf {
    spool().join("tmp")
}

fn ready_dir() -> PathBuf {
    spool().join("ready")
}

/// The path relative to the Spool path with `/` separators.
fn relative(path: &Path) -> String {
    path.strip_prefix(spool())
        .expect("a Spool path")
        .iter()
        .map(|part| part.to_str().expect("UTF-8"))
        .collect::<Vec<_>>()
        .join("/")
}

/// Installs the hook that saves the manifests at each rename into the Ready_Area.
fn install_hook(fs: &MemFs) -> Snapshots {
    let snapshots: Snapshots = Arc::new(Mutex::new(Vec::new()));
    let saved = Arc::clone(&snapshots);
    let view = fs.clone();
    fs.on_call(move |call| {
        let Some(to) = call.to.as_deref() else {
            return;
        };
        if call.op != Op::RenameNoReplace || !to.starts_with(ready_dir()) {
            return;
        }
        let destination = relative(to);
        let mut manifest_lines = Vec::new();
        for path in view.entries(&tmp_dir()) {
            let is_manifest = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("manifest_"));
            if !is_manifest {
                continue;
            }
            let Some(bytes) = view.contents(&path) else {
                continue;
            };
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let lines: Vec<String> = text.lines().map(str::to_owned).collect();
            if lines.contains(&destination) {
                manifest_lines.extend(lines);
            }
        }
        saved.lock().unwrap().push(Snapshot {
            destination,
            manifest_lines,
        });
    });
    snapshots
}

/// Runs one workload that ends in a shutdown, with the hook installed.
fn run_case(
    mut steps: Vec<Step>,
    compression: bool,
    record_limit: u32,
    per_session: bool,
) -> Result<(Outcome, Snapshots), TestCaseError> {
    steps.push(Step::Shutdown);
    let mut config = workload::config(compression);
    config.batch_record_limit = record_limit;
    config.session_batching = if per_session {
        SessionBatching::PerSession
    } else {
        SessionBatching::PerHost
    };
    let fs = MemFs::new();
    let snapshots = install_hook(&fs);
    let outcome = workload::run_on(
        fs,
        workload::new_clock(),
        &Workload { config, steps },
        1,
        workload::FIRST_PID,
    );
    prop_assert_eq!(outcome.start_error.as_deref(), None);
    prop_assert!(!outcome.log.contains("batch failed"), "{}", outcome.log);
    // Control: Records that were sent must have landed, or the checks below see nothing.
    if !outcome.sent.is_empty() {
        let landed = landings(&outcome.calls)?
            .iter()
            .any(|landing| landing.kind == ReadyPath::Batch);
        prop_assert!(
            landed,
            "{} Records sent, no Batch_File landed",
            outcome.sent.len()
        );
    }
    Ok((outcome, snapshots))
}

/// One rename into the Ready_Area.
#[derive(Debug, Clone)]
struct Landing {
    /// Index in the call log.
    index: usize,
    from: PathBuf,
    to: PathBuf,
    kind: ReadyPath,
}

fn landings(calls: &[Call]) -> Result<Vec<Landing>, TestCaseError> {
    let mut found = Vec::new();
    for (index, call) in calls.iter().enumerate() {
        if call.op != Op::RenameNoReplace {
            continue;
        }
        let to = call.to.clone().expect("a rename has a destination");
        if !to.starts_with(ready_dir()) {
            continue;
        }
        let kind = parse_ready_path(&relative(&to));
        prop_assert!(kind.is_some(), "not a Ready_Area name: {}", to.display());
        found.push(Landing {
            index,
            from: call.path.clone(),
            to,
            kind: kind.expect("checked"),
        });
    }
    Ok(found)
}

/// The text of a landed Batch_File, decompressed when it is a `.yaml.zst`.
fn batch_text(fs: &MemFs, path: &Path) -> Result<String, TestCaseError> {
    let bytes = fs.contents(path);
    prop_assert!(bytes.is_some(), "{} is not a file", path.display());
    let bytes = bytes.expect("checked");
    let plain = if path.extension().is_some_and(|ext| ext == "zst") {
        zstd::stream::decode_all(bytes.as_slice()).expect("a finished zstd frame")
    } else {
        bytes
    };
    Ok(String::from_utf8(plain).expect("UTF-8 YAML"))
}

/// The Payload_File landings that the Batch_File `text` names.
fn referenced<'a>(landings: &'a [Landing], text: &str) -> Vec<&'a Landing> {
    landings
        .iter()
        .filter(|landing| {
            landing.kind == ReadyPath::Payload && text.contains(&relative(&landing.to))
        })
        .collect()
}

/// The Batch_File landings, each with its text and the Payload_Files it references.
fn batch_landings<'a>(
    fs: &MemFs,
    landings: &'a [Landing],
) -> Result<Vec<(&'a Landing, Vec<&'a Landing>)>, TestCaseError> {
    let mut batches = Vec::new();
    for landing in landings.iter().filter(|l| l.kind == ReadyPath::Batch) {
        let text = batch_text(fs, &landing.to)?;
        batches.push((landing, referenced(landings, &text)));
    }
    Ok(batches)
}

fn check_property_6(outcome: &Outcome, snapshots: &Snapshots) -> Result<(), TestCaseError> {
    let calls = &outcome.calls;
    let landings = landings(calls)?;
    let tmp = tmp_dir();

    // No other call creates, links, or writes a file in the Ready_Area, and every Staging_File
    // is created directly in the Tmp_Area.
    for call in calls {
        match call.op {
            Op::CreateNew | Op::Write | Op::SyncAll | Op::LinkNoReplace => {
                prop_assert!(
                    !call.path.starts_with(ready_dir()),
                    "{:?} on {}",
                    call.op,
                    call.path.display()
                );
                prop_assert!(
                    call.to
                        .as_deref()
                        .is_none_or(|to| !to.starts_with(ready_dir())),
                    "{call:?}"
                );
            }
            _ => {}
        }
        if call.op == Op::CreateNew && call.path.starts_with(tmp_dir()) {
            prop_assert_eq!(call.path.parent(), Some(tmp.as_path()));
        }
    }

    // Every Ready_Area file has exactly one rename into it, from a file directly in the
    // Tmp_Area, and every such rename left a file.
    let mut destinations = HashSet::new();
    for landing in &landings {
        prop_assert_eq!(landing.from.parent(), Some(tmp.as_path()));
        prop_assert!(destinations.insert(landing.to.clone()), "{:?}", landing.to);
    }
    let in_ready: BTreeSet<String> = files_under(&outcome.fs, spool(), "ready")
        .into_iter()
        .collect();
    let renamed: BTreeSet<String> = landings.iter().map(|l| relative(&l.to)).collect();
    prop_assert_eq!(&in_ready, &renamed);

    // Every Element is in a finished, parsable file, and every Record landed.
    let report = check_ready_area(&outcome.fs, spool());
    prop_assert!(report.is_ok(), "{:?}", report.as_ref().err());
    let report = report.expect("checked");
    prop_assert_eq!(report.records.len(), outcome.sent.len());
    let spilled = outcome.sent.iter().filter(|s| s.spilled.is_some()).count();
    prop_assert_eq!(report.payload_files.len(), spilled);

    let snapshots = snapshots.lock().unwrap().clone();
    // Each Payload_File was named in a manifest before its rename.
    for landing in landings.iter().filter(|l| l.kind == ReadyPath::Payload) {
        let destination = relative(&landing.to);
        let named = snapshots
            .iter()
            .any(|s| s.destination == destination && s.manifest_lines.contains(&destination));
        prop_assert!(named, "no manifest line before {destination}");
    }

    for (batch, payloads) in batch_landings(&outcome.fs, &landings)? {
        let destination = relative(&batch.to);
        // The last write_all precedes the sync_all, which precedes the rename.
        let tmp = &batch.from;
        let sync = calls[..batch.index]
            .iter()
            .rposition(|c| c.op == Op::SyncAll && &c.path == tmp);
        prop_assert!(
            sync.is_some(),
            "no sync_all of {} before its rename",
            tmp.display()
        );
        let sync = sync.expect("checked");
        let writes_before = calls[..sync]
            .iter()
            .filter(|c| c.op == Op::Write && &c.path == tmp)
            .count();
        prop_assert!(writes_before > 0, "no write_all of {}", tmp.display());
        prop_assert!(
            !calls[sync..batch.index]
                .iter()
                .any(|c| c.op == Op::Write && &c.path == tmp),
            "write_all after sync_all of {}",
            tmp.display()
        );

        // The manifest named the destination, and every referenced Payload_File.
        let snapshot = snapshots.iter().find(|s| s.destination == destination);
        prop_assert!(snapshot.is_some(), "no manifest line before {destination}");
        let snapshot = snapshot.expect("checked");
        prop_assert!(snapshot.manifest_lines.contains(&destination));

        // Every referenced Payload_File was renamed and its directory flushed before.
        for payload in payloads {
            prop_assert!(payload.index < batch.index, "{:?}", payload.to);
            prop_assert!(
                snapshot.manifest_lines.contains(&relative(&payload.to)),
                "manifest of {destination} lacks {:?}",
                payload.to
            );
            let directory = payload.to.parent().expect("a Payload_Directory");
            let flushed = calls[payload.index..batch.index]
                .iter()
                .any(|c| c.op == Op::SyncDir && c.path == directory);
            prop_assert!(
                flushed,
                "no flush of {} before {destination}",
                directory.display()
            );
        }
    }
    Ok(())
}

fn check_property_7(outcome: &Outcome) -> Result<(), TestCaseError> {
    let calls = &outcome.calls;
    let landings = landings(calls)?;

    for (batch, payloads) in batch_landings(&outcome.fs, &landings)? {
        let mut protected: Vec<&Path> = vec![batch.to.as_path()];
        protected.extend(payloads.iter().map(|payload| payload.to.as_path()));
        for call in &calls[batch.index + 1..] {
            for path in protected.iter() {
                prop_assert!(
                    call.path != *path && call.to.as_deref() != Some(*path),
                    "{call:?} touches {} after its landing",
                    path.display()
                );
            }
        }
    }

    // No call removes a Ready_Area file or renames out of the Ready_Area, and every directory
    // above a landed file is still there.
    for call in calls {
        prop_assert!(
            !(call.op == Op::RemoveFile && call.path.starts_with(ready_dir())),
            "{call:?}"
        );
        prop_assert!(
            !(call.op == Op::RenameNoReplace && call.path.starts_with(ready_dir())),
            "{call:?}"
        );
    }
    for landing in &landings {
        for ancestor in landing.to.ancestors().skip(1) {
            if ancestor.starts_with(ready_dir()) {
                prop_assert!(
                    outcome.fs.exists(ancestor),
                    "{} was removed",
                    ancestor.display()
                );
            }
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Feature: mitm-logger-spool, Property 6: Nothing reaches the Ready_Area before it is
    /// complete and flushed.
    ///
    /// **Validates: Requirements 1.2, 2.1, 2.2, 7.1, 7.2, 8.5, 9.12, 10.5, 10.7**
    #[test]
    fn nothing_reaches_the_ready_area_before_it_is_complete_and_flushed(
        steps in prop::collection::vec(step_strategy(), 0..14),
        compression in prop::bool::ANY,
        record_limit in 1u32..=4,
        per_session in prop::bool::ANY,
    ) {
        let (outcome, snapshots) = run_case(steps, compression, record_limit, per_session)?;
        check_property_6(&outcome, &snapshots)?;
    }

    /// Feature: mitm-logger-spool, Property 7: Landed files are never touched again.
    ///
    /// **Validates: Requirements 2.6, 2.7, 8.9**
    #[test]
    fn landed_files_are_never_touched_again(
        steps in prop::collection::vec(step_strategy(), 0..14),
        compression in prop::bool::ANY,
        record_limit in 1u32..=4,
        per_session in prop::bool::ANY,
    ) {
        let (outcome, _) = run_case(steps, compression, record_limit, per_session)?;
        check_property_7(&outcome)?;
    }
}
