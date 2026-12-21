//! Properties 23 and 24: kill-point sweeps over a workload.
//!
//! Feature: mitm-logger-spool, Properties 23 and 24. Each case runs a random workload that
//! ends with a Graceful_Shutdown once with nothing frozen, as the reference for the bytes of
//! every landed file, and then once per Port call index `n` with the `MemFs` frozen after `n`
//! calls, which is the in-memory form of killing the process at that call. The crash image is
//! checked first, then a new run starts on it and the result is checked again.
//!
//! The Journal_Lines of an image are checked before the restart. A kill between the rename of
//! a Batch_File and its Journal_Line leaves a Landing_Manifest, and a kill after the line and
//! before the manifest's deletion leaves a line that the startup collection then makes stale
//! (Requirement 9 criteria 12 and 13). A Journal_Line is a hint, so a line that names a file
//! the collection removed is not a defect after the restart.
//!
//! Property 23 (task 11.17) sweeps `CrashKind::Process`; Property 24 (task 11.18) sweeps
//! `CrashKind::PowerLoss`.
//!
//! **Validates: Requirements 2.14, 7.4, 8.8, 9.3, 9.13, 9.14, 10.1, 10.2, 10.3, 10.4, 10.9, 11.3, 11.7**
//! (Property 23)
//!
//! **Validates: Requirements 9.15, 10.6, 10.8, 10.9** (Property 24)

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::time::Duration;

use mitm_record::record::Record;
use mitm_spool::SpoolConfig;
use mitm_spool::layout::parse_ready_path;
use mitm_testkit::{CrashKind, MemFs, Op};
use proptest::prelude::*;

mod support;

use support::crash::{
    ReadyReport, check_journal_lines, check_ready_area, files_under, for_each_kill_point, restart,
    spool,
};
use support::journal_reader::read_journal;
use support::workload::{self, HOSTS, INLINE_LIMIT, Outcome, Step, Workload, run, run_on};

/// Random workloads per property. Each one is run once per Port call index.
const CASES: u32 = 48;

/// The most that a generated body is long.
const BODY_MAX: usize = 160;

fn body() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        1 => prop::collection::vec(any::<u8>(), 0..=INLINE_LIMIT as usize),
        1 => prop::collection::vec(any::<u8>(), (INLINE_LIMIT as usize + 1)..=BODY_MAX),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        5 => (0usize..HOSTS.len(), body())
            .prop_map(|(host, body)| Step::Exchange { host, body }),
        2 => (0usize..HOSTS.len()).prop_map(|host| Step::SessionClose { host }),
        2 => (0u64..130).prop_map(|secs| Step::Advance(Duration::from_secs(secs))),
        1 => Just(Step::RotateJournal),
    ]
}

/// A random workload that ends with a Graceful_Shutdown, so the reference run lands everything.
fn workloads() -> impl Strategy<Value = Workload> {
    (
        any::<bool>(),
        1u32..=3,
        prop::collection::vec(step(), 1..=5),
    )
        .prop_map(|(compression, record_limit, mut steps)| {
            steps.push(Step::Shutdown);
            Workload {
                config: SpoolConfig {
                    batch_record_limit: record_limit,
                    ..workload::config(compression)
                },
                steps,
            }
        })
}

/// The path relative to the Spool path, with `/` separators.
fn relative(path: &Path) -> Option<String> {
    let relative = path.strip_prefix(spool()).ok()?;
    let parts: Option<Vec<&str>> = relative.iter().map(|part| part.to_str()).collect();
    Some(parts?.join("/"))
}

/// Every file of the Ready_Area with its bytes, by path relative to the Spool path.
fn ready_files(fs: &MemFs) -> BTreeMap<String, Vec<u8>> {
    files_under(fs, spool(), "ready")
        .into_iter()
        .filter_map(|path| {
            let bytes = fs.contents(&spool().join(&path))?;
            Some((path, bytes))
        })
        .collect()
}

/// The destination of every rename into the Ready_Area that the run completed.
fn renamed_into_ready(outcome: &Outcome) -> BTreeSet<String> {
    let ready = spool().join("ready");
    outcome
        .calls
        .iter()
        .filter(|call| call.op == Op::RenameNoReplace)
        .filter_map(|call| call.to.as_deref())
        .filter(|to| to.starts_with(&ready))
        .filter_map(relative)
        .collect()
}

/// The Ready_Area files that a complete line of a Landing_Manifest in the Tmp_Area names.
fn manifest_named(fs: &MemFs) -> BTreeSet<String> {
    let mut named = BTreeSet::new();
    for path in files_under(fs, spool(), "tmp") {
        if !path.starts_with("tmp/manifest_") {
            continue;
        }
        let Some(bytes) = fs.contents(&spool().join(&path)) else {
            continue;
        };
        let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes[..end]).into_owned();
        named.extend(
            text.lines()
                .filter(|l| parse_ready_path(l).is_some())
                .map(str::to_owned),
        );
    }
    named
}

/// For each connection or Session, the presence of sequence number n > 0 implies n - 1.
fn check_sequences(records: &[Record]) -> Result<(), String> {
    let key = |record: &Record| {
        record
            .connection_id()
            .unwrap_or_else(|| record.session_id())
    };
    let present: HashSet<_> = records
        .iter()
        .filter_map(|record| Some((key(record), record.sequence()?)))
        .collect();
    for (id, sequence) in &present {
        if *sequence > 0 && !present.contains(&(*id, sequence - 1)) {
            return Err(format!(
                "sequence {sequence} of {id:?} without {}",
                sequence - 1
            ));
        }
    }
    Ok(())
}

/// Checks on a crash image, before any restart. `exact` is true for a `Process` image, whose
/// Ready_Area holds exactly the files whose rename completed; a `PowerLoss` image may hold
/// fewer, because a rename whose directory was not flushed is lost.
fn check_image(
    outcome: &Outcome,
    image: &MemFs,
    reference: &BTreeMap<String, Vec<u8>>,
    exact: bool,
) -> Result<ReadyReport, String> {
    let report = check_ready_area(image, spool())?;
    check_sequences(&report.records)?;
    let ready = ready_files(image);
    let renamed = renamed_into_ready(outcome);
    for (path, bytes) in &ready {
        if !renamed.contains(path) {
            return Err(format!(
                "{path}: in the Ready_Area without a completed rename"
            ));
        }
        // A landed file never changes, so it is as the unfrozen run wrote it.
        if reference.get(path) != Some(bytes) {
            return Err(format!("{path}: differs from the file at its rename"));
        }
    }
    if exact && let Some(lost) = renamed.iter().find(|path| !ready.contains_key(*path)) {
        return Err(format!("{lost}: renamed into the Ready_Area and then gone"));
    }
    Ok(report)
}

/// What a kill point showed beyond the checks.
#[derive(Debug, Default, Clone, Copy)]
struct Facts {
    /// Batch_Files in the image without a Journal_Line that the restart collected.
    unjournaled_collected: usize,
    /// Crash images whose Ready_Area held a file, which shows the sweep checks something.
    nonempty_ready: usize,
    /// Files that the run without a kill landed in the Ready_Area.
    landed: usize,
    /// Landed files that the `PowerLoss` image at the end of that run kept.
    kept_at_end: usize,
}

/// Property 23 for one kill point.
fn check_process_kill(
    n: usize,
    outcome: &Outcome,
    image: &MemFs,
    workload: &Workload,
    reference: &BTreeMap<String, Vec<u8>>,
) -> Result<Facts, String> {
    let at = |message: String| format!("n={n}: {message}");
    let report = check_image(outcome, image, reference, true).map_err(at)?;
    // Before the restart, every Journal_Line names a file that the writer had landed.
    check_journal_lines(image, spool()).map_err(at)?;
    let before = read_journal(image, spool());
    for file in &before.files {
        if file.is_final && !file.fragment.is_empty() {
            return Err(at(format!(
                "{}: a final Journal_File ends in a partial line",
                file.name
            )));
        }
    }
    let ready_before = ready_files(image);
    let named = manifest_named(image);

    let again = restart(image.clone(), outcome, workload);
    if let Some(error) = &again.start_error {
        return Err(at(format!("the new run did not start: {error}")));
    }

    // The new run left every earlier Journal_File as it was and made one that sorts after.
    let after = read_journal(image, spool());
    for file in &before.files {
        let now = after
            .file(&file.name)
            .ok_or_else(|| at(format!("{}: removed", file.name)))?;
        if now.lines != file.lines || now.fragment != file.fragment {
            return Err(at(format!("{}: changed by the new run", file.name)));
        }
    }
    let fresh: Vec<_> = after
        .files
        .iter()
        .filter(|file| before.file(&file.name).is_none())
        .collect();
    let [fresh] = fresh.as_slice() else {
        return Err(at(format!("{} new Journal_Files", fresh.len())));
    };
    if before.files.iter().any(|file| file.stamp >= fresh.stamp) {
        return Err(at(format!(
            "{}: does not sort after the earlier files",
            fresh.name
        )));
    }
    if !fresh.lines.is_empty() || !fresh.fragment.is_empty() {
        return Err(at(format!("{}: the restart appended to it", fresh.name)));
    }

    // The Tmp_Area is empty, and the collection removed exactly the files a complete manifest
    // line named.
    let tmp = files_under(image, spool(), "tmp");
    if !tmp.is_empty() {
        return Err(at(format!("Staging_Files remain: {tmp:?}")));
    }
    let ready_after = ready_files(image);
    for (path, bytes) in &ready_after {
        if ready_before.get(path) != Some(bytes) {
            return Err(at(format!("{path}: new or changed by the restart")));
        }
    }
    let removed: BTreeSet<String> = ready_before
        .keys()
        .filter(|path| !ready_after.contains_key(*path))
        .cloned()
        .collect();
    let expected: BTreeSet<String> = ready_before
        .keys()
        .filter(|path| named.contains(*path))
        .cloned()
        .collect();
    if removed != expected {
        return Err(at(format!(
            "removed {removed:?}, a manifest named {expected:?}"
        )));
    }
    // A Batch_File that stays has its Journal_Line: a file landed without one still had its
    // manifest, so the collection removed it.
    let lines: HashSet<String> = before.lines().into_iter().collect();
    for path in &report.batch_files {
        if ready_after.contains_key(path) && !lines.contains(path) {
            return Err(at(format!(
                "{path}: stays in the Ready_Area without a Journal_Line"
            )));
        }
    }
    check_ready_area(image, spool()).map_err(at)?;
    let unjournaled_collected = report
        .batch_files
        .iter()
        .filter(|path| !lines.contains(*path) && removed.contains(*path))
        .count();
    Ok(Facts {
        unjournaled_collected,
        ..Facts::default()
    })
}

/// Property 24 for one kill point.
fn check_power_loss(
    n: usize,
    outcome: &Outcome,
    image: &MemFs,
    workload: &Workload,
    reference: &BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    let at = |message: String| format!("n={n}: {message}");
    check_image(outcome, image, reference, false).map_err(at)?;
    let ready_before = ready_files(image);

    let again = restart(image.clone(), outcome, workload);
    if let Some(error) = &again.start_error {
        return Err(at(format!("the new run did not start: {error}")));
    }
    // The restart collects and sweeps, and lists no Ready_Area directory (Requirement 10
    // criterion 9).
    let tmp = spool().join("tmp");
    let journal = spool().join("journal");
    let ready = spool().join("ready");
    for call in &again.calls {
        let allowed = match call.op {
            Op::ReadDir => call.path == tmp || call.path == journal,
            Op::Read => call.path.starts_with(&tmp),
            Op::RenameNoReplace | Op::LinkNoReplace => false,
            _ => true,
        };
        if !allowed {
            return Err(at(format!("the restart made {call:?}")));
        }
        if call.op == Op::ReadDir && call.path.starts_with(&ready) {
            return Err(at(format!("the restart listed {}", call.path.display())));
        }
    }
    let tmp_left = files_under(image, spool(), "tmp");
    if !tmp_left.is_empty() {
        return Err(at(format!("Staging_Files remain: {tmp_left:?}")));
    }
    let ready_after = ready_files(image);
    for (path, bytes) in &ready_after {
        if ready_before.get(path) != Some(bytes) {
            return Err(at(format!("{path}: new or changed by the restart")));
        }
    }
    check_ready_area(image, spool()).map_err(at)?;
    Ok(())
}

/// The Spool of an earlier run that started and shut down, as a `Process` crash image whose
/// every entry counts as durable. It is the second form of the Property 24 sweep, next to the
/// sweep on an empty `MemFs`: startup flushes the Spool directory, so the files that a run
/// lands survive a power loss in both forms.
fn seed_spool(workload: &Workload) -> Outcome {
    let start_only = Workload {
        config: workload.config.clone(),
        steps: vec![Step::Shutdown],
    };
    run_on(
        MemFs::new(),
        workload::new_clock(),
        &start_only,
        1,
        workload::FIRST_PID,
    )
}

/// Sweeps every kill point of `workload` and returns the first failure with the facts summed.
/// With `seeded`, the workload runs on a copy of [`seed_spool`] instead of an empty `MemFs`.
fn sweep(workload: &Workload, kind: CrashKind, seeded: bool) -> Result<(usize, Facts), String> {
    let seed = seeded.then(|| seed_spool(workload));
    let run_at = |freeze: Option<usize>| match &seed {
        None => run(workload, freeze),
        Some(seed) => {
            let fs = seed.fs.crash_image(CrashKind::Process);
            if let Some(n) = freeze {
                fs.freeze_after(n);
            }
            run_on(
                fs,
                workload::new_clock(),
                workload,
                3,
                workload::FIRST_PID + 2,
            )
        }
    };
    let reference = run_at(None);
    if let Some(error) = &reference.start_error {
        return Err(format!("the reference run did not start: {error}"));
    }
    let reference_files = ready_files(&reference.fs);
    let mut failure = None;
    let mut points = 0;
    let mut total = Facts {
        landed: reference_files.len(),
        ..Facts::default()
    };
    let end = reference.calls.len();
    let mut visit = |n: usize, outcome: &Outcome, image: MemFs| {
        points += 1;
        // A run that was not cut short and then lost power keeps every file it landed: startup
        // and every landing flushed the directories that hold them.
        if kind == CrashKind::PowerLoss && n == end {
            let kept = ready_files(&image);
            total.kept_at_end = kept.len();
            if failure.is_none() && kept != reference_files {
                failure = Some(format!(
                    "n={n}: a power loss after a graceful run kept {:?}, the run landed {:?}",
                    kept.keys().collect::<Vec<_>>(),
                    reference_files.keys().collect::<Vec<_>>()
                ));
            }
        }
        if !ready_files(&image).is_empty() {
            total.nonempty_ready += 1;
        }
        if failure.is_some() {
            return;
        }
        let checked = match kind {
            CrashKind::Process => {
                check_process_kill(n, outcome, &image, workload, &reference_files).map(Some)
            }
            CrashKind::PowerLoss => {
                check_power_loss(n, outcome, &image, workload, &reference_files).map(|()| None)
            }
        };
        match checked {
            Ok(Some(facts)) => total.unjournaled_collected += facts.unjournaled_collected,
            Ok(None) => {}
            Err(message) => failure = Some(message),
        }
    };
    if seeded {
        for n in 0..=reference.calls.len() {
            let outcome = run_at(Some(n));
            let image = outcome.fs.crash_image(kind);
            visit(n, &outcome, image);
        }
    } else {
        for_each_kill_point(workload, kind, &mut visit);
    }
    match failure {
        Some(message) => Err(message),
        None => Ok((points, total)),
    }
}

fn fail(message: String) -> TestCaseError {
    TestCaseError::fail(message)
}

/// A fixed workload with a spilled body, an inline body, and a Session close.
fn fixed_workload(compression: bool) -> Workload {
    Workload {
        config: workload::config(compression),
        steps: vec![
            Step::Exchange {
                host: 0,
                body: (0..150).map(|i| u8::try_from(i).unwrap()).collect(),
            },
            Step::SessionClose { host: 1 },
            Step::RotateJournal,
            Step::Exchange {
                host: 0,
                body: b"small".to_vec(),
            },
            Step::Shutdown,
        ],
    }
}

/// The kill between the rename of a Batch_File and the append of its Journal_Line happens at
/// some call, and the collection then removes the file and its Payload_Files.
#[test]
fn kill_between_rename_and_journal_line() {
    for compression in [false, true] {
        let workload = fixed_workload(compression);
        let (points, facts) = sweep(&workload, CrashKind::Process, false).unwrap();
        assert!(points > 20, "only {points} kill points");
        assert!(
            facts.unjournaled_collected > 0,
            "no kill point fell between a rename and its Journal_Line"
        );
        assert!(facts.nonempty_ready > 0);
    }
}

/// A power-loss sweep on a durable Spool sees landed files in some images, so Property 24 does
/// not pass because every Ready_Area is empty.
#[test]
fn power_loss_images_hold_landed_files() {
    for compression in [false, true] {
        let workload = fixed_workload(compression);
        let (points, facts) = sweep(&workload, CrashKind::PowerLoss, true).unwrap();
        assert!(points > 20, "only {points} kill points");
        assert!(
            facts.nonempty_ready > 0,
            "no power-loss image held a Ready_Area file"
        );
        assert!(facts.landed > 0);
        assert_eq!(facts.kept_at_end, facts.landed);
    }
}

/// Startup flushes the Spool directory, so a power loss on an empty `MemFs` keeps landed
/// files after a graceful run, and some earlier kill points keep files too.
#[test]
fn power_loss_on_an_empty_memfs_keeps_landed_files() {
    for compression in [false, true] {
        let workload = fixed_workload(compression);
        let (points, facts) = sweep(&workload, CrashKind::PowerLoss, false).unwrap();
        assert!(points > 20, "only {points} kill points");
        assert!(facts.landed > 0, "the run landed no file");
        assert_eq!(
            facts.kept_at_end, facts.landed,
            "a graceful run lost files to a power loss"
        );
        assert!(
            facts.nonempty_ready > 1,
            "only the graceful-end image held a Ready_Area file"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Property 23: an abrupt kill at any call leaves a valid Ready_Area.
    ///
    /// **Validates: Requirements 2.14, 7.4, 8.8, 9.3, 9.13, 9.14, 10.1, 10.2, 10.3, 10.4, 10.9, 11.3, 11.7**
    #[test]
    fn an_abrupt_kill_at_any_call_leaves_a_valid_ready_area(workload in workloads()) {
        let (points, _) = sweep(&workload, CrashKind::Process, false).map_err(fail)?;
        prop_assert!(points > 0);
    }

    /// Property 24: a power loss at any call leaves complete files.
    ///
    /// **Validates: Requirements 9.15, 10.6, 10.8, 10.9**
    #[test]
    fn a_power_loss_at_any_call_leaves_complete_files(workload in workloads()) {
        let (points, facts) = sweep(&workload, CrashKind::PowerLoss, true).map_err(fail)?;
        prop_assert!(points > 0);
        prop_assert_eq!(facts.kept_at_end, facts.landed);
        let (_, facts) = sweep(&workload, CrashKind::PowerLoss, false).map_err(fail)?;
        prop_assert_eq!(facts.kept_at_end, facts.landed);
        prop_assert!(facts.landed == 0 || facts.nonempty_ready > 0);
    }
}
