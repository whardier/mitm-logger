//! Properties 8 and 9: failed writes under Requirement 2 criterion 4.
//!
//! Feature: mitm-logger-spool, Property 8: A failure at any Port call drops only its own Batch
//!
//! Each case generates a workload, runs it once without a failure to learn which Port calls
//! it makes after startup, and then runs it again once for every `(Op, nth)` pair of those
//! calls, failing that one call with `MemFs::fail_on`. Each failed run must lose exactly the
//! Records of one Batch (or one Record, for a failed payload move or Batch open), leave no
//! file of the failed Batch in the Ready_Area or the Tmp_Area, log the failure, and land every
//! other Record.
//!
//! **Validates: Requirements 2.3, 2.4, 2.18, 6.6, 8.6**
//!
//! Feature: mitm-logger-spool, Property 9: A failed Batch takes its Payload_Files with it
//!
//! The same sweep, over workloads that always spill a body, restricted to the calls made after
//! the first Payload_File was moved. When a Batch fails after a Payload_File of one of its
//! Records was moved, that Payload_File is absent from the Ready_Area afterwards.
//!
//! **Validates: Requirements 8.7**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use mitm_record::record::{BatchKey, batch_key, record_identifier};
use mitm_spool::SpoolConfig;
use mitm_testkit::{Call, MemFs, Op};
use proptest::prelude::*;

mod support;

use support::crash::{ReadyReport, check_ready_area, files_under};
use support::workload::{
    self, FIRST_PID, HOSTS, INLINE_LIMIT, Outcome, Step, Workload, new_clock, run_on,
};

const CASES: u32 = 64;

/// The most that a body generated for these workloads is long.
const BIG_BODY_MAX: usize = 160;

fn spool() -> &'static Path {
    Path::new(workload::SPOOL)
}

/// A body that stays inline or that spills, since the workload Inline_Payload_Limit is 64.
fn body() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        1 => prop::collection::vec(any::<u8>(), 0..=INLINE_LIMIT as usize),
        1 => big_body(),
    ]
}

/// A body above the Inline_Payload_Limit, so that the workload spills it.
fn big_body() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(any::<u8>(), (INLINE_LIMIT as usize + 1)..=BIG_BODY_MAX)
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        5 => (0usize..HOSTS.len(), body())
            .prop_map(|(host, body)| Step::Exchange { host, body }),
        1 => (0usize..HOSTS.len()).prop_map(|host| Step::SessionClose { host }),
        1 => (0u64..130).prop_map(|secs| Step::Advance(Duration::from_secs(secs))),
    ]
}

fn settings(compression: bool, record_limit: u32) -> SpoolConfig {
    SpoolConfig {
        batch_record_limit: record_limit,
        ..workload::config(compression)
    }
}

/// A random workload that ends with a Graceful_Shutdown, so every open Batch lands or fails.
fn workloads() -> impl Strategy<Value = Workload> {
    (
        any::<bool>(),
        1u32..=3,
        prop::collection::vec(step(), 1..=5),
    )
        .prop_map(|(compression, record_limit, mut steps)| {
            steps.push(Step::Shutdown);
            Workload {
                config: settings(compression, record_limit),
                steps,
            }
        })
}

/// Like [`workloads`], and it always starts with an Exchange that spills a body.
fn spilling_workloads() -> impl Strategy<Value = Workload> {
    (workloads(), 0usize..HOSTS.len(), big_body()).prop_map(|(mut workload, host, body)| {
        workload.steps.insert(0, Step::Exchange { host, body });
        workload
    })
}

/// A Port call that a failure can be injected into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Target {
    op: Op,
    /// The 1-based call number of `op` over the whole life of the `MemFs`.
    nth: usize,
    /// The index of the call in the call log of the run without a failure.
    index: usize,
}

fn run_with(workload: &Workload, failure: Option<(Op, usize)>) -> Outcome {
    let fs = MemFs::new();
    if let Some((op, nth)) = failure {
        fs.fail_on(op, nth);
    }
    run_on(fs, new_clock(), workload, 1, FIRST_PID)
}

/// The number of Port calls that startup makes, which every run of any workload shares.
fn startup_calls(workload: &Workload) -> usize {
    let startup_only = Workload {
        config: workload.config.clone(),
        steps: Vec::new(),
    };
    run_with(&startup_only, None).calls.len()
}

/// Every Port call that `calls` holds after the first `startup` calls, as an injection target.
fn targets(calls: &[Call], startup: usize) -> Vec<Target> {
    let mut counts: HashMap<Op, usize> = HashMap::new();
    let mut found = Vec::new();
    for (index, call) in calls.iter().enumerate() {
        let nth = counts.entry(call.op).or_insert(0);
        *nth += 1;
        if index >= startup {
            found.push(Target {
                op: call.op,
                nth: *nth,
                index,
            });
        }
    }
    found
}

/// What the log of a run says happened to Batches and Records.
#[derive(Debug, Default)]
struct LogEvents {
    /// `(batch_id, elements)` of each "batch failed" entry.
    failed: Vec<(String, u64)>,
    /// `(batch_id, elements)` of each "batch could not be opened" entry.
    unopened: Vec<(String, u64)>,
    /// The number of "payload move failed" entries.
    moves: usize,
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let start = line.find(&format!("{name}="))? + name.len() + 1;
    line.get(start..)?.split_whitespace().next()
}

fn log_events(log: &str) -> Result<LogEvents, String> {
    let mut events = LogEvents::default();
    for line in log.lines() {
        let batch = |line: &str| -> Result<(String, u64), String> {
            let id = field(line, "batch_id").ok_or_else(|| format!("no batch_id: {line}"))?;
            let elements = field(line, "elements")
                .and_then(|text| text.parse().ok())
                .ok_or_else(|| format!("no elements: {line}"))?;
            if !line.contains("cause=") {
                return Err(format!("no cause: {line}"));
            }
            Ok((id.to_owned(), elements))
        };
        if line.contains("batch failed batch_id=") {
            events.failed.push(batch(line)?);
        } else if line.contains("batch could not be opened") {
            events.unopened.push(batch(line)?);
        } else if line.contains("payload move failed") {
            events.moves += 1;
        }
    }
    Ok(events)
}

/// The file name of `path`.
fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The Payload_File paths that a run moved into the Ready_Area, by every successful and failed
/// rename whose destination is in a Payload_Directory.
fn payload_moves(calls: &[Call]) -> Vec<&Call> {
    calls
        .iter()
        .filter(|call| call.op == Op::RenameNoReplace)
        .filter(|call| {
            call.to
                .as_ref()
                .is_some_and(|to| to.to_string_lossy().contains("/payload/"))
        })
        .collect()
}

/// What `check` learned about a failed run.
#[derive(Debug)]
struct Verdict {
    events: LogEvents,
    report: ReadyReport,
    /// The identifiers of the sent Records that did not land.
    lost: Vec<String>,
}

/// Checks the invariants of Property 8 on a run into which `failed_op` was injected (or on a
/// run without a failure, for `None`).
fn check(workload: &Workload, outcome: &Outcome, failed_op: Option<Op>) -> Result<Verdict, String> {
    if let Some(error) = &outcome.start_error {
        return Err(format!("startup failed: {error}"));
    }
    let report = check_ready_area(&outcome.fs, spool())?;
    let events = log_events(&outcome.log)?;

    // No Record is written twice, and no foreign Record appears.
    let landed: Vec<String> = report.records.iter().map(record_identifier).collect();
    let landed_set: BTreeSet<&String> = landed.iter().collect();
    if landed_set.len() != landed.len() {
        return Err(format!("a Record is in two Batch_Files: {landed:?}"));
    }
    let sent: Vec<String> = outcome
        .sent
        .iter()
        .map(|sent| record_identifier(&sent.record))
        .collect();
    if let Some(foreign) = landed.iter().find(|id| !sent.contains(id)) {
        return Err(format!("{foreign} landed but was never sent"));
    }
    let lost: Vec<String> = sent
        .iter()
        .filter(|id| !landed_set.contains(id))
        .cloned()
        .collect();

    // One failure event at most, and the Records it names are exactly the Records that are gone.
    let event_count = events.failed.len() + events.unopened.len() + events.moves;
    if event_count > 1 {
        return Err(format!("{event_count} failure entries: {}", outcome.log));
    }
    let wrote = failed_op == Some(Op::Write);
    match (events.failed.first(), events.unopened.first(), events.moves) {
        (None, None, 0) => {
            if !lost.is_empty() {
                return Err(format!(
                    "{lost:?} lost without a log entry: {}",
                    outcome.log
                ));
            }
        }
        (Some((_, elements)), _, _) => {
            // A Record whose Element write failed is not counted in `elements`.
            let count = u64::try_from(lost.len()).unwrap_or(u64::MAX);
            let allowed = if wrote {
                count == *elements || count == elements.saturating_add(1)
            } else {
                count == *elements
            };
            if !allowed {
                return Err(format!(
                    "{count} Records lost, the log says {elements} Elements: {}",
                    outcome.log
                ));
            }
        }
        (None, Some(_), _) | (None, None, _) => {
            if lost.len() != 1 {
                return Err(format!(
                    "{} Records lost, expected 1: {}",
                    lost.len(),
                    outcome.log
                ));
            }
        }
    }

    // The lost Records are one run of consecutive Records of one Batch_Key, so every other
    // Batch of every key, including later Batches of that key, landed whole.
    let mut groups: HashMap<BatchKey, Vec<bool>> = HashMap::new();
    for sent in &outcome.sent {
        let key = batch_key(&sent.record, workload.config.session_batching);
        let gone = lost.contains(&record_identifier(&sent.record));
        groups.entry(key).or_default().push(gone);
    }
    let affected = groups
        .values()
        .filter(|flags| flags.contains(&true))
        .count();
    if affected > 1 {
        return Err(format!("Records of {affected} Batch_Keys were lost"));
    }
    for flags in groups.values() {
        let first = flags.iter().position(|gone| *gone);
        let last = flags.iter().rposition(|gone| *gone);
        if let (Some(first), Some(last)) = (first, last)
            && flags[first..=last].iter().any(|gone| !gone)
        {
            return Err(format!("the lost Records are not consecutive: {flags:?}"));
        }
    }

    // No file of a failed Batch is in the Ready_Area or the Tmp_Area.
    let failed_ids = events.failed.iter().chain(events.unopened.iter());
    for (id, _) in failed_ids {
        if let Some(file) = report
            .batch_files
            .iter()
            .find(|file| base_name(file).starts_with(id.as_str()))
        {
            return Err(format!("{file} is a file of the failed Batch {id}"));
        }
    }
    // A failed delete of a Staging_File is a second fault, which is outside this property.
    if failed_op != Some(Op::RemoveFile) {
        let staging = files_under(&outcome.fs, spool(), "tmp");
        if !staging.is_empty() {
            return Err(format!("Staging_Files left in the Tmp_Area: {staging:?}"));
        }
    }

    // Every Payload_File in the Ready_Area belongs to a Record that landed.
    for payload in &report.payload_files {
        let name = base_name(payload);
        if !landed.iter().any(|id| name.starts_with(&format!("{id}_"))) {
            return Err(format!("{payload} belongs to no Record that landed"));
        }
    }

    Ok(Verdict {
        events,
        report,
        lost,
    })
}

fn fail(message: String) -> TestCaseError {
    TestCaseError::fail(message)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Property 8: a failure at any Port call drops only its own Batch.
    ///
    /// **Validates: Requirements 2.3, 2.4, 2.18, 6.6, 8.6**
    #[test]
    fn a_failure_at_any_port_call_drops_only_its_own_batch(workload in workloads()) {
        let baseline = run_with(&workload, None);
        let clean = check(&workload, &baseline, None).map_err(fail)?;
        prop_assert!(clean.lost.is_empty(), "the baseline lost {:?}", clean.lost);
        prop_assert!(
            clean.events.failed.is_empty() && clean.events.unopened.is_empty(),
            "the baseline failed: {}",
            baseline.log
        );

        let startup = startup_calls(&workload);
        for target in targets(&baseline.calls, startup) {
            let outcome = run_with(&workload, Some((target.op, target.nth)));
            check(&workload, &outcome, Some(target.op)).map_err(|message| {
                fail(format!(
                    "failing {:?} call {} (call {} of the run): {message}",
                    target.op, target.nth, target.index
                ))
            })?;
        }
    }

    /// Property 9: a failed Batch takes its Payload_Files with it.
    ///
    /// **Validates: Requirements 8.7**
    #[test]
    fn a_failed_batch_takes_its_payload_files_with_it(workload in spilling_workloads()) {
        let baseline = run_with(&workload, None);
        let first_move = baseline
            .calls
            .iter()
            .position(|call| {
                call.op == Op::RenameNoReplace
                    && call.to.as_ref().is_some_and(|to| to.to_string_lossy().contains("/payload/"))
            })
            .ok_or_else(|| fail(format!("no Payload_File was moved: {}", baseline.log)))?;

        let startup = startup_calls(&workload);
        let mut exercised = 0usize;
        for target in targets(&baseline.calls, startup) {
            if target.index <= first_move {
                continue;
            }
            let outcome = run_with(&workload, Some((target.op, target.nth)));
            let context = format!(
                "failing {:?} call {} (call {} of the run)",
                target.op, target.nth, target.index
            );
            let verdict = check(&workload, &outcome, Some(target.op))
                .map_err(|message| fail(format!("{context}: {message}")))?;
            if verdict.events.failed.is_empty() {
                continue;
            }
            // A Payload_File that was moved for a Record that did not land is a file of the
            // failed Batch, because a Batch failure loses that Batch's Records only.
            let landed: Vec<String> = verdict.report.records.iter().map(record_identifier).collect();
            for call in payload_moves(&outcome.calls) {
                let Some(to) = call.to.as_ref() else { continue };
                let name = to.file_name().and_then(|name| name.to_str()).unwrap_or_default();
                let belongs_to_landed = landed.iter().any(|id| name.starts_with(&format!("{id}_")));
                if !belongs_to_landed {
                    exercised += 1;
                    prop_assert!(
                        !outcome.fs.exists(to),
                        "{context}: the Payload_File {} of a failed Batch is still in the Ready_Area",
                        to.display()
                    );
                }
            }
            prop_assert!(!verdict.lost.is_empty(), "{context}: the failed Batch lost no Record");
        }
        prop_assert!(
            exercised > 0,
            "no injected failure hit a Batch after a Payload_File was moved: {}",
            baseline.log
        );
    }
}

/// Runs `workload` on a new `MemFs` that fails `op` on call `nth`.
fn failing(workload: &Workload, op: Op, nth: usize) -> Outcome {
    run_with(workload, Some((op, nth)))
}

fn exchange(host: usize, body: &[u8]) -> Step {
    Step::Exchange {
        host,
        body: body.to_vec(),
    }
}

/// The Records of `outcome` that are in the Ready_Area, by Record_Identifier.
fn landed_ids(outcome: &Outcome) -> Vec<String> {
    check_ready_area(&outcome.fs, spool())
        .expect("a readable Ready_Area")
        .records
        .iter()
        .map(record_identifier)
        .collect()
}

fn sent_ids(outcome: &Outcome) -> Vec<String> {
    outcome
        .sent
        .iter()
        .map(|sent| record_identifier(&sent.record))
        .collect()
}

/// Requirement 2 criterion 3: when the destination name exists, the existing file stays as it
/// is and the new Batch fails, and the Batch's Payload_Files go with it.
#[test]
fn a_destination_that_exists_fails_the_batch_and_is_left_unchanged() {
    let big = vec![7u8; 100];
    let workload = Workload {
        config: settings(false, 1),
        steps: vec![exchange(0, &big), exchange(0, b"small"), Step::Shutdown],
    };
    let baseline = run_with(&workload, None);
    // The first Batch_File that the run lands is the one the existing file stands in for.
    let destination = baseline
        .calls
        .iter()
        .find(|call| {
            call.op == Op::RenameNoReplace
                && call
                    .to
                    .as_ref()
                    .is_some_and(|to| to.to_string_lossy().contains("/http/"))
        })
        .and_then(|call| call.to.clone())
        .expect("a landing rename");

    let fs = MemFs::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a runtime");
    let existing = b"another writer's file".to_vec();
    runtime.block_on(async {
        use mitm_ports::{FileSystem, WritableFile};
        let parent = destination.parent().expect("a bucket directory");
        fs.create_dir_all(parent, 0o700).await.expect("directories");
        let mut file = fs.create_new(&destination, 0o600).await.expect("a file");
        file.write_all(&existing).await.expect("a write");
    });
    let outcome = run_on(fs, new_clock(), &workload, 1, FIRST_PID);

    assert_eq!(outcome.fs.contents(&destination), Some(existing.clone()));
    assert!(
        outcome.log.contains("already exists"),
        "the cause is logged: {}",
        outcome.log
    );
    let events = log_events(&outcome.log).expect("log entries");
    assert_eq!(events.failed.len(), 1, "{}", outcome.log);
    assert_eq!(events.failed[0].1, 1);

    // Take the other writer's file away and check everything else as usual.
    runtime.block_on(async {
        use mitm_ports::FileSystem;
        outcome.fs.remove_file(&destination).await.expect("removed");
    });
    let verdict = check(&workload, &outcome, None).expect("the invariants hold");
    assert_eq!(verdict.lost.len(), 1);
    assert_eq!(verdict.report.records.len(), 1, "the second Batch landed");
    assert!(
        verdict.report.payload_files.is_empty(),
        "the spilled body of the failed Batch is deleted: {:?}",
        verdict.report.payload_files
    );
}

/// Requirements 6 criterion 6 and 2 criterion 4: a failure while the compressed frame is
/// written drops the Batch, and nothing is written uncompressed in its place.
#[test]
fn a_failed_frame_write_drops_the_batch_and_writes_nothing_uncompressed() {
    let workload = Workload {
        config: settings(true, 1),
        steps: vec![exchange(0, b"one"), exchange(0, b"two"), Step::Shutdown],
    };
    let baseline = run_with(&workload, None);
    let startup = startup_calls(&workload);
    // Every `write_all` that the run makes into a Staging_File of a Batch_File: those whose
    // file is later renamed into a Time_Bucket.
    let batch_files: BTreeSet<_> = baseline
        .calls
        .iter()
        .filter(|call| call.op == Op::RenameNoReplace)
        .filter(|call| {
            call.to
                .as_ref()
                .is_some_and(|to| to.to_string_lossy().contains("/http/"))
        })
        .map(|call| call.path.clone())
        .collect();
    assert_eq!(batch_files.len(), 2);
    let writes: Vec<Target> = targets(&baseline.calls, startup)
        .into_iter()
        .filter(|target| {
            target.op == Op::Write && batch_files.contains(&baseline.calls[target.index].path)
        })
        .collect();
    assert!(writes.len() >= 2, "{writes:?}");

    for target in writes {
        let outcome = failing(&workload, target.op, target.nth);
        let verdict = check(&workload, &outcome, Some(Op::Write))
            .unwrap_or_else(|message| panic!("{target:?}: {message}"));
        assert_eq!(
            verdict.events.failed.len(),
            1,
            "{target:?}: {}",
            outcome.log
        );
        assert_eq!(landed_ids(&outcome).len(), 1, "{target:?}");
        for file in &verdict.report.batch_files {
            assert!(
                file.ends_with(".yaml.zst"),
                "{target:?}: {file} is not compressed"
            );
        }
        assert_eq!(sent_ids(&outcome).len(), 2);
    }
}

/// Requirement 8 criterion 6: a failed payload move drops only that Record, and the Batch
/// continues with the Records after it.
#[test]
fn a_failed_payload_move_drops_only_its_record() {
    let big = vec![9u8; 100];
    let workload = Workload {
        config: settings(false, 3),
        steps: vec![
            exchange(0, b"first"),
            exchange(0, &big),
            exchange(0, b"third"),
            Step::Shutdown,
        ],
    };
    let baseline = run_with(&workload, None);
    let startup = startup_calls(&workload);
    let moves: Vec<Target> = targets(&baseline.calls, startup)
        .into_iter()
        .filter(|target| {
            target.op == Op::RenameNoReplace
                && baseline.calls[target.index]
                    .to
                    .as_ref()
                    .is_some_and(|to| to.to_string_lossy().contains("/payload/"))
        })
        .collect();
    assert_eq!(moves.len(), 1);

    let outcome = failing(&workload, moves[0].op, moves[0].nth);
    let verdict = check(&workload, &outcome, Some(Op::RenameNoReplace)).expect("invariants hold");
    assert_eq!(verdict.events.moves, 1, "{}", outcome.log);
    assert!(verdict.events.failed.is_empty(), "{}", outcome.log);
    assert_eq!(verdict.lost.len(), 1);
    assert_eq!(verdict.report.records.len(), 2, "the Batch continued");
    assert!(verdict.report.payload_files.is_empty());
    // The dropped Record is the one with the large body.
    let dropped = outcome
        .sent
        .iter()
        .find(|sent| record_identifier(&sent.record) == verdict.lost[0])
        .expect("a sent Record");
    assert!(dropped.spilled.is_some());
}
