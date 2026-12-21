//! Properties 26, 27, and 29: the finalize journal.
//!
//! Feature: mitm-logger-spool, Properties 26, 27, and 29 (Property 28 is withdrawn with
//! Requirement 9 criterion 18, and its number is not reused).
//!
//! - Property 26: every Journal_Line names a Batch_File that was in the Ready_Area when the line
//!   was appended, after its rename and directory flush, in the order the renames completed,
//!   as one `write_all` from the journal task only; a file in the Ready_Area at the end of a
//!   graceful run has exactly one Journal_Line; no `sync_all` is issued on a Journal_File.
//! - Property 27: each new Journal_File name is the 26-character timestamp, `_`, the pid, and
//!   `.log`, and sorts byte-wise after every name that existed when it was created, whatever
//!   the clock reads; the writer appends only to the newest file it created.
//! - Property 29: the Consumer rule of Requirement 9 criterion 19 (a Journal_File is final
//!   exactly when a later timestamp prefix exists), evaluated by the reference reader before
//!   every Port call of a run, never calls a file final while the writer can append to it.
//!
//! Every property runs on a `MemFs` whose `on_call` hook records each Port call with its
//! per-operation ordinal, whether an injected failure fires on it, and the tokio task that made
//! it. The hook also reads the Journal_Directory through `support/journal_reader.rs`, which
//! logs no call, so the state after every call is checked.
//!
//! **Validates: Requirements 9.1, 9.2, 9.3, 9.4, 9.5, 9.6, 9.7, 9.9, 9.10, 9.11, 9.16, 9.17,
//! 9.19, 11.9**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mitm_ports::{DirEntry, FileMeta, FileSystem, NormalizedHost, WritableFile};
use mitm_record::ids::{IdGenerator, RunId, SpoolTimestamp};
use mitm_record::payload::Payload;
use mitm_record::record::Record;
use mitm_spool::layout::{ReadyPath, parse_ready_path};
use mitm_spool::{SpoolHandle, SpoolWriter};
use mitm_testkit::{Call, MemFs, Op};
use proptest::prelude::*;

mod support;

use support::crash::{check_ready_area, files_under, spool};
use support::journal_reader::{JournalView, read_journal, stamp_of};
use support::log_capture::run_captured;
use support::workload::{
    self, FIRST_PID, HOSTS, INLINE_LIMIT, SPOOL, START_SECS, Step, Workload, journal_dir,
    new_clock, run_on,
};

const CASES: u32 = 64;

/// One Port call as the hook saw it.
#[derive(Debug, Clone)]
struct Ev {
    op: Op,
    path: PathBuf,
    to: Option<PathBuf>,
    /// The 1-based number of this call among the calls of the same operation.
    ordinal: usize,
    /// True when an injected failure fires on this call.
    failed: bool,
    /// The tokio task that made the call. `None` outside a task.
    task: Option<tokio::task::Id>,
}

#[derive(Default)]
struct TraceState {
    counts: HashMap<Op, usize>,
    events: Vec<Ev>,
    violations: Vec<String>,
    /// Journal_Files that the run created, in creation order, as (path, timestamp prefix).
    created: Vec<(PathBuf, String)>,
    /// The Journal_Lines of each file (by timestamp prefix) at the last observation.
    seen: BTreeMap<String, Vec<String>>,
    /// The file (by timestamp prefix) and event index of the last write that did not fail.
    pending: Option<(String, usize)>,
    /// Every Journal_Line observed, with the index of the write event that appended it.
    appended: Vec<(String, usize)>,
}

#[derive(Clone)]
struct Trace {
    plan: Arc<Vec<(Op, usize)>>,
    state: Arc<Mutex<TraceState>>,
}

/// What a traced run left behind.
struct Traced {
    outcome: workload::Outcome,
    events: Vec<Ev>,
    violations: Vec<String>,
    created: Vec<(PathBuf, String)>,
    appended: Vec<(String, usize)>,
    view: JournalView,
}

fn in_journal_dir(path: &Path) -> bool {
    path.parent() == Some(journal_dir().as_path())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned()
}

impl Trace {
    /// Injects `plan` into `fs` and installs the hook.
    fn install(fs: &MemFs, plan: &[(Op, usize)]) -> Trace {
        for (op, nth) in plan {
            fs.fail_on(*op, *nth);
        }
        let trace = Trace {
            plan: Arc::new(plan.to_vec()),
            state: Arc::default(),
        };
        let hook_trace = trace.clone();
        let hook_fs = fs.clone();
        fs.on_call(move |call| hook_trace.on_call(&hook_fs, call));
        trace
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TraceState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn on_call(&self, fs: &MemFs, call: &Call) {
        let mut st = self.lock();
        let view = observe(&mut st, fs);
        let counter = st.counts.entry(call.op).or_insert(0);
        *counter += 1;
        let ordinal = *counter;
        let failed = self.plan.contains(&(call.op, ordinal));
        let index = st.events.len();
        st.events.push(Ev {
            op: call.op,
            path: call.path.clone(),
            to: call.to.clone(),
            ordinal,
            failed,
            task: tokio::task::try_id(),
        });
        if !in_journal_dir(&call.path) {
            return;
        }
        let name = file_name(&call.path);
        match call.op {
            Op::CreateNew if !failed => {
                let Some(stamp) = stamp_of(&name).map(str::to_owned) else {
                    st.violations
                        .push(format!("created {name}: no timestamp prefix"));
                    return;
                };
                if name != format!("{stamp}_{FIRST_PID}.log") {
                    st.violations
                        .push(format!("created {name}: not <timestamp>_<pid>.log"));
                }
                let latest_existing = view.files.iter().map(|file| file.stamp.clone()).max();
                let latest_created = st.created.last().map(|(_, stamp)| stamp.clone());
                for other in latest_existing.into_iter().chain(latest_created) {
                    if stamp <= other {
                        st.violations
                            .push(format!("created {name}: not later than {other}"));
                    }
                }
                st.created.push((call.path.clone(), stamp));
            }
            Op::Write => {
                let newest = st.created.last().map(|(path, _)| path.clone());
                if newest.as_ref() != Some(&call.path) {
                    st.violations.push(format!(
                        "write to {name}, which is not the newest created file {newest:?}"
                    ));
                }
                let Some(stamp) = stamp_of(&name).map(str::to_owned) else {
                    return;
                };
                if view
                    .files
                    .iter()
                    .any(|file| file.stamp == stamp && file.is_final)
                {
                    st.violations
                        .push(format!("write to {name}, which the reader classes final"));
                }
                if !failed {
                    st.pending = Some((stamp, index));
                }
            }
            Op::SyncAll => st
                .violations
                .push(format!("sync_all on the Journal_File {name}")),
            _ => {}
        }
    }

    /// Observes the state after the last call and returns what the run left.
    fn finish(&self, fs: &MemFs, outcome: workload::Outcome) -> Traced {
        let mut st = self.lock();
        let view = observe(&mut st, fs);
        Traced {
            outcome,
            events: st.events.clone(),
            violations: st.violations.clone(),
            created: st.created.clone(),
            appended: st.appended.clone(),
            view,
        }
    }
}

/// Reads the Journal_Directory with the reference reader, attributes every new Journal_Line to
/// the write that was just made, and checks the finality rule of the state.
fn observe(st: &mut TraceState, fs: &MemFs) -> JournalView {
    let view = read_journal(fs, spool());
    let pending = st.pending.take();
    for file in &view.files {
        let known = st.seen.get(&file.stamp).cloned().unwrap_or_default();
        if file.lines.len() < known.len() || file.lines[..known.len()] != known[..] {
            st.violations
                .push(format!("{}: earlier lines changed", file.name));
        } else if file.lines.len() > known.len() {
            let grown = file.lines.len() - known.len();
            match &pending {
                Some((stamp, index)) if *stamp == file.stamp && grown == 1 => {
                    st.appended.push((file.lines[known.len()].clone(), *index));
                }
                _ => st.violations.push(format!(
                    "{}: grew by {grown} lines without exactly one write to it",
                    file.name
                )),
            }
        }
        if !file.fragment.is_empty() {
            st.violations
                .push(format!("{}: ends with a partial line", file.name));
        }
        st.seen.insert(file.stamp.clone(), file.lines.clone());
    }
    if let Some((_, stamp)) = st.created.last()
        && view
            .files
            .iter()
            .any(|file| file.stamp == *stamp && file.is_final)
    {
        let stamp = stamp.clone();
        st.violations
            .push(format!("the newest created file {stamp} is classed final"));
    }
    view
}

/// Runs `workload` on a new `MemFs` with the failures of `plan` injected.
fn run_traced(workload: &Workload, plan: &[(Op, usize)]) -> Traced {
    let fs = MemFs::new();
    let trace = Trace::install(&fs, plan);
    let outcome = run_on(fs.clone(), new_clock(), workload, 1, FIRST_PID);
    trace.finish(&fs, outcome)
}

/// The Batch_Files that a run moved into the Ready_Area, in the order the renames completed.
fn batch_renames(events: &[Ev]) -> Vec<(String, usize)> {
    events
        .iter()
        .enumerate()
        .filter(|(_, ev)| ev.op == Op::RenameNoReplace && !ev.failed)
        .filter_map(|(index, ev)| {
            let relative = ev.to.as_ref()?.strip_prefix(SPOOL).ok()?.to_str()?;
            matches!(parse_ready_path(relative), Some(ReadyPath::Batch))
                .then(|| (relative.to_owned(), index))
        })
        .collect()
}

fn is_subsequence(part: &[String], whole: &[String]) -> bool {
    let mut rest = whole.iter();
    part.iter().all(|line| rest.any(|other| other == line))
}

// ---------------------------------------------------------------------------------------------
// Strategies
// ---------------------------------------------------------------------------------------------

fn host_body_strategy() -> impl Strategy<Value = (usize, Vec<u8>)> {
    (0usize..3, prop::collection::vec(any::<u8>(), 0..40))
}

fn secs(strategy: std::ops::Range<u64>) -> impl Strategy<Value = Duration> {
    strategy.prop_map(Duration::from_secs)
}

/// A step of a Property 26 workload.
fn step26() -> impl Strategy<Value = Step> {
    prop_oneof![
        5 => host_body_strategy().prop_map(|(host, body)| Step::Exchange { host, body }),
        2 => (0usize..3, 65usize..160)
            .prop_map(|(host, len)| Step::Exchange { host, body: vec![7; len] }),
        2 => (0usize..3).prop_map(|host| Step::SessionClose { host }),
        2 => secs(0..4000).prop_map(Step::Advance),
        1 => Just(Step::RotateJournal),
    ]
}

/// A step of a Property 29 workload.
fn step29() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => host_body_strategy().prop_map(|(host, body)| Step::Exchange { host, body }),
        1 => (0usize..3, 65usize..160)
            .prop_map(|(host, len)| Step::Exchange { host, body: vec![7; len] }),
        3 => Just(Step::RotateJournal),
        2 => Just(Step::RenameJournal),
        1 => Just(Step::RemoveJournal),
        2 => secs(0..4000).prop_map(Step::Advance),
        1 => secs(0..4000).prop_map(Step::AdvanceWall),
        1 => secs(0..4000).prop_map(Step::RewindWall),
    ]
}

fn plan_strategy(ops: Vec<Op>, max_len: usize) -> impl Strategy<Value = Vec<(Op, usize)>> {
    prop::collection::vec((prop::sample::select(ops), 1usize..30), 0..=max_len)
}

fn workload_of(steps: Vec<Step>, rotation: bool, compression: bool, record_limit: u32) -> Workload {
    let mut config = workload::config(compression);
    config.journal_rotation = rotation;
    config.batch_record_limit = record_limit;
    Workload { config, steps }
}

// ---------------------------------------------------------------------------------------------
// Property 26
// ---------------------------------------------------------------------------------------------

fn check26(workload: &Workload, plan: &[(Op, usize)]) -> Result<(), String> {
    let traced = run_traced(workload, plan);
    let log = &traced.outcome.log;
    let context = format!("plan {plan:?}\nsteps {:?}\n{log}", workload.steps);
    if let Some(error) = &traced.outcome.start_error {
        return if plan.is_empty() {
            Err(format!(
                "startup failed with no injection: {error}\n{context}"
            ))
        } else {
            Ok(())
        };
    }
    if let Some(violation) = traced.violations.first() {
        return Err(format!("{violation}\n{context}"));
    }
    let fs = &traced.outcome.fs;
    let report = check_ready_area(fs, spool()).map_err(|error| format!("{error}\n{context}"))?;

    // Journal_Files hold nothing but Journal_Lines, each beginning with `ready/`.
    let lines = traced.view.lines();
    for file in &traced.view.files {
        if !file.fragment.is_empty() {
            return Err(format!("{}: bytes after the last LF\n{context}", file.name));
        }
    }
    for line in &lines {
        if !line.starts_with("ready/") || !matches!(parse_ready_path(line), Some(ReadyPath::Batch))
        {
            return Err(format!(
                "Journal_Line {line:?} is not a Batch_File path\n{context}"
            ));
        }
    }
    let appended: Vec<&String> = traced.appended.iter().map(|(line, _)| line).collect();
    if appended.len() != lines.len() || appended.iter().zip(&lines).any(|(a, b)| *a != b) {
        return Err(format!(
            "observed {appended:?} but the files hold {lines:?}\n{context}"
        ));
    }

    // Each Journal_Line is one write_all, and every write goes from one task.
    let journal_writes: Vec<&Ev> = traced
        .events
        .iter()
        .filter(|ev| ev.op == Op::Write && in_journal_dir(&ev.path))
        .collect();
    let succeeded = journal_writes.iter().filter(|ev| !ev.failed).count();
    if succeeded != lines.len() {
        return Err(format!(
            "{succeeded} successful journal writes for {} lines\n{context}",
            lines.len()
        ));
    }
    let tasks: Vec<_> = journal_writes.iter().map(|ev| ev.task).collect();
    if tasks.iter().any(Option::is_none) || tasks.windows(2).any(|pair| pair[0] != pair[1]) {
        return Err(format!(
            "journal writes from more than one task: {tasks:?}\n{context}"
        ));
    }

    // Each line: its rename and a flush of its bucket came first, and nothing removed it.
    let renames = batch_renames(&traced.events);
    let mut last_rename = None;
    for (line, write_index) in &traced.appended {
        let destination = Path::new(SPOOL).join(line);
        let Some((_, rename_index)) = renames
            .iter()
            .rfind(|(path, index)| path == line && index < write_index)
        else {
            return Err(format!(
                "{line} was journaled with no earlier rename\n{context}"
            ));
        };
        let flushed = traced.events.iter().enumerate().any(|(index, ev)| {
            ev.op == Op::SyncDir
                && !ev.failed
                && index > *rename_index
                && index < *write_index
                && Some(ev.path.as_path()) == destination.parent()
        });
        if !flushed {
            return Err(format!(
                "{line} was journaled before its bucket was flushed\n{context}"
            ));
        }
        let removed = traced.events.iter().enumerate().any(|(index, ev)| {
            ev.op == Op::RemoveFile
                && !ev.failed
                && index > *rename_index
                && index < *write_index
                && ev.path == destination
        });
        if removed {
            return Err(format!(
                "{line} was removed before it was journaled\n{context}"
            ));
        }
        if last_rename.is_some_and(|previous| previous >= *rename_index) {
            return Err(format!(
                "{line} is out of the order of the renames\n{context}"
            ));
        }
        last_rename = Some(*rename_index);
    }

    // A graceful run: the Ready_Area holds the files with a line, each once, and nothing else.
    let mut unique = lines.clone();
    unique.sort();
    unique.dedup();
    if unique.len() != lines.len() {
        return Err(format!(
            "a Journal_Line appears twice: {lines:?}\n{context}"
        ));
    }
    let mut landed = report.batch_files.clone();
    landed.sort();
    if landed != unique {
        return Err(format!(
            "Ready_Area holds {landed:?} but the journal lists {unique:?}\n{context}"
        ));
    }
    // No Payload_File of a Batch that was removed stays in the Ready_Area.
    let spilled = report
        .records
        .iter()
        .filter(|record| match record {
            Record::HttpExchange(exchange) => {
                matches!(exchange.request_body.payload, Payload::Spilled { .. })
            }
            _ => false,
        })
        .count();
    if report.payload_files.len() != spilled {
        return Err(format!(
            "{} Payload_Files for {spilled} landed spilled payloads: {:?}\n{context}",
            report.payload_files.len(),
            report.payload_files
        ));
    }
    if plan.is_empty() && log.contains("batch failed") {
        return Err(format!("a Batch failed with no injection\n{context}"));
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// **Property 26: The journal lists exactly the landed Batch_Files**
    ///
    /// **Validates: Requirements 9.4, 9.5, 9.6, 9.10, 9.11**
    #[test]
    fn journal_lists_exactly_the_landed_batch_files(
        steps in prop::collection::vec(step26(), 0..14),
        rotation in any::<bool>(),
        compression in any::<bool>(),
        record_limit in 1u32..4,
        plan in plan_strategy(
            vec![Op::Write, Op::CreateNew, Op::RenameNoReplace, Op::SyncDir, Op::CreateDir],
            3,
        ),
    ) {
        let mut steps = steps;
        steps.push(Step::Shutdown);
        let workload = workload_of(steps, rotation, compression, record_limit);
        let result = check26(&workload, &plan);
        prop_assert!(result.is_ok(), "{}", result.unwrap_err());
    }
}

/// The journal task's append and its retry on a new Journal_File both fail: the Batch_File and
/// its Payload_File are gone from the Ready_Area, and the failure is logged.
#[test]
fn append_and_retry_both_failing_remove_the_landed_files() {
    let workload = workload_of(
        vec![
            Step::Exchange {
                host: 0,
                body: vec![9; 100],
            },
            Step::Shutdown,
        ],
        true,
        false,
        1,
    );
    let clean = run_traced(&workload, &[]);
    assert_eq!(clean.violations, Vec::<String>::new());
    let first = clean
        .events
        .iter()
        .find(|ev| ev.op == Op::Write && in_journal_dir(&ev.path))
        .expect("a journal write")
        .ordinal;
    let plan = [(Op::Write, first), (Op::Write, first + 1)];
    let traced = run_traced(&workload, &plan);
    assert_eq!(traced.violations, Vec::<String>::new());
    assert!(traced.outcome.start_error.is_none());
    assert_eq!(traced.view.lines(), Vec::<String>::new());
    assert_eq!(
        files_under(&traced.outcome.fs, spool(), "ready"),
        Vec::<String>::new()
    );
    assert!(
        traced.outcome.log.contains("batch failed"),
        "{}",
        traced.outcome.log
    );
    // The retry did create a second Journal_File, and the write to it failed too.
    assert_eq!(traced.created.len(), 2);
    check26(&workload, &plan).unwrap();
}

/// Control: with no failure every Record lands with exactly one Journal_Line.
#[test]
fn clean_run_journals_every_batch_once() {
    let workload = workload_of(
        vec![
            Step::Exchange {
                host: 0,
                body: vec![1; 100],
            },
            Step::SessionClose { host: 1 },
            Step::RotateJournal,
            Step::Exchange {
                host: 2,
                body: b"x".to_vec(),
            },
            Step::Shutdown,
        ],
        true,
        true,
        1,
    );
    check26(&workload, &[]).unwrap();
    let traced = run_traced(&workload, &[]);
    assert_eq!(traced.view.lines().len(), 3);
    assert_eq!(traced.view.files.len(), 2);
}

// ---------------------------------------------------------------------------------------------
// Property 27
// ---------------------------------------------------------------------------------------------

/// A file that exists in the Journal_Directory before the run starts.
#[derive(Debug, Clone)]
struct Existing {
    offset_secs: i64,
    nanos: u32,
    pid: u32,
    suffix: usize,
    lines: usize,
    fragment: bool,
}

const SUFFIXES: [&str; 3] = [".log", ".log.1", ".log.gz"];

impl Existing {
    fn name(&self) -> String {
        let secs = u64::try_from(i64::try_from(START_SECS).unwrap() + self.offset_secs).unwrap();
        let stamp = SpoolTimestamp::from_duration(Duration::new(secs, self.nanos)).unwrap();
        format!("{stamp}_{}{}", self.pid, SUFFIXES[self.suffix])
    }

    fn bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for index in 0..self.lines {
            bytes.extend_from_slice(format!("ready/old-{index}\n").as_bytes());
        }
        if self.fragment {
            bytes.extend_from_slice(b"ready/partial");
        }
        bytes
    }
}

fn existing_strategy() -> impl Strategy<Value = Existing> {
    (
        prop_oneof![
            3 => Just(0i64),
            2 => -2i64..=2,
            5 => -1_000_000i64..=1_000_000,
        ],
        prop_oneof![
            2 => Just(0u32),
            1 => Just(999_999_999u32),
            3 => 0u32..1_000_000_000,
        ],
        1u32..100_000,
        0usize..SUFFIXES.len(),
        0usize..3,
        any::<bool>(),
    )
        .prop_map(
            |(offset_secs, nanos, pid, suffix, lines, fragment)| Existing {
                offset_secs,
                nanos,
                pid,
                suffix,
                lines,
                fragment,
            },
        )
}

fn step27() -> impl Strategy<Value = Step> {
    prop_oneof![
        3 => host_body_strategy().prop_map(|(host, body)| Step::Exchange { host, body }),
        4 => Just(Step::RotateJournal),
        2 => secs(0..5000).prop_map(Step::Advance),
        2 => secs(0..5000).prop_map(Step::AdvanceWall),
        2 => secs(0..2_000_000).prop_map(Step::RewindWall),
    ]
}

const JUNK_NAMES: [&str; 3] = ["notes.txt", "README", "2026"];

/// A `MemFs` whose Journal_Directory already holds `files`.
fn prepared_fs(files: &BTreeMap<String, Vec<u8>>) -> MemFs {
    let fs = MemFs::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        fs.create_dir_all(&journal_dir(), 0o700).await.unwrap();
        for (name, bytes) in files {
            let mut file = fs
                .create_new(&journal_dir().join(name), 0o600)
                .await
                .unwrap();
            file.write_all(bytes).await.unwrap();
        }
    });
    fs
}

fn check27(
    existing: &[Existing],
    junk: usize,
    steps: Vec<Step>,
    rotation: bool,
) -> Result<(), String> {
    let mut files: BTreeMap<String, Vec<u8>> = existing
        .iter()
        .map(|file| (file.name(), file.bytes()))
        .collect();
    for name in JUNK_NAMES.iter().take(junk) {
        files.insert((*name).to_owned(), b"junk".to_vec());
    }
    let rotations = steps
        .iter()
        .filter(|step| matches!(step, Step::RotateJournal))
        .count();
    let workload = workload_of(steps, rotation, false, 1);
    let fs = prepared_fs(&files);
    let before = fs.calls().len();
    let outcome = run_on(fs.clone(), new_clock(), &workload, 1, FIRST_PID);
    let context = format!(
        "existing {:?}\nsteps {:?}\n{}",
        files.keys(),
        workload.steps,
        outcome.log
    );
    if let Some(error) = &outcome.start_error {
        return Err(format!("startup failed: {error}\n{context}"));
    }

    let mut known: Vec<String> = files.keys().cloned().collect();
    let mut created: Vec<String> = Vec::new();
    for call in fs.calls().iter().skip(before) {
        if !in_journal_dir(&call.path) {
            continue;
        }
        let name = file_name(&call.path);
        match call.op {
            Op::CreateNew => {
                let stamp = stamp_of(&name)
                    .ok_or_else(|| format!("{name}: no timestamp prefix\n{context}"))?
                    .to_owned();
                if name != format!("{stamp}_{FIRST_PID}.log") {
                    return Err(format!("{name}: not <timestamp>_<pid>.log\n{context}"));
                }
                for other in &known {
                    let Some(other_stamp) = stamp_of(other) else {
                        continue;
                    };
                    if stamp.as_str() <= other_stamp || name.as_str() <= other.as_str() {
                        return Err(format!("{name} does not sort after {other}\n{context}"));
                    }
                }
                known.push(name.clone());
                created.push(name);
            }
            Op::Write => {
                if created.last() != Some(&name) {
                    return Err(format!(
                        "write to {name}; the newest created file is {:?}\n{context}",
                        created.last()
                    ));
                }
            }
            Op::RemoveFile | Op::RenameNoReplace => {
                return Err(format!("{:?} of {name}\n{context}", call.op));
            }
            _ => {}
        }
    }
    for (name, bytes) in &files {
        if fs.contents(&journal_dir().join(name)).as_ref() != Some(bytes) {
            return Err(format!("{name} changed\n{context}"));
        }
    }
    if created.is_empty() || created.len() < 1 + rotations {
        return Err(format!(
            "{} files created for {rotations} rotation requests\n{context}",
            created.len()
        ));
    }
    let mut on_disk: Vec<String> = fs
        .entries(&journal_dir())
        .iter()
        .map(|path| file_name(path))
        .collect();
    on_disk.sort();
    known.sort();
    if on_disk != known {
        return Err(format!(
            "directory holds {on_disk:?}, expected {known:?}\n{context}"
        ));
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// **Property 27: Journal_File names sort in creation order**
    ///
    /// **Validates: Requirements 9.1, 9.2, 9.3, 9.7, 9.9**
    #[test]
    fn journal_file_names_sort_in_creation_order(
        existing in prop::collection::vec(existing_strategy(), 0..6),
        junk in 0usize..=JUNK_NAMES.len(),
        steps in prop::collection::vec(step27(), 0..14),
        rotation in any::<bool>(),
    ) {
        let result = check27(&existing, junk, steps, rotation);
        prop_assert!(result.is_ok(), "{}", result.unwrap_err());
    }
}

/// Control: names equal to, later than, and earlier than the clock, all with other pids.
#[test]
fn new_name_is_latest_existing_plus_one_nanosecond() {
    let existing = [(5i64, 999_999_999u32), (0, 0), (-9, 1)].map(|(offset_secs, nanos)| Existing {
        offset_secs,
        nanos,
        pid: 7,
        suffix: 0,
        lines: 1,
        fragment: true,
    });
    check27(
        &existing,
        3,
        vec![
            Step::Exchange {
                host: 0,
                body: b"a".to_vec(),
            },
            Step::RotateJournal,
            Step::RewindWall(Duration::from_secs(1000)),
            Step::RotateJournal,
        ],
        true,
    )
    .unwrap();
    let files: BTreeMap<String, Vec<u8>> = existing
        .iter()
        .map(|file| (file.name(), file.bytes()))
        .collect();
    let fs = prepared_fs(&files);
    let workload = workload_of(vec![], true, false, 1);
    let outcome = run_on(fs.clone(), new_clock(), &workload, 1, FIRST_PID);
    assert_eq!(outcome.start_error, None);
    let view = read_journal(&fs, spool());
    let newest = view.newest().unwrap();
    let expected = SpoolTimestamp::from_duration(Duration::new(START_SECS + 5, 999_999_999))
        .unwrap()
        .as_duration()
        + Duration::from_nanos(1);
    assert_eq!(
        newest.stamp,
        SpoolTimestamp::from_duration(expected).unwrap().render()
    );
}

// ---------------------------------------------------------------------------------------------
// Property 29
// ---------------------------------------------------------------------------------------------

fn check29(workload: &Workload, plan: &[(Op, usize)]) -> Result<(), String> {
    let traced = run_traced(workload, plan);
    let context = format!(
        "plan {plan:?}\nsteps {:?}\n{}",
        workload.steps, traced.outcome.log
    );
    if let Some(error) = &traced.outcome.start_error {
        return if plan.is_empty() {
            Err(format!(
                "startup failed with no injection: {error}\n{context}"
            ))
        } else {
            Ok(())
        };
    }
    if let Some(violation) = traced.violations.first() {
        return Err(format!("{violation}\n{context}"));
    }

    // The newest file of the directory is never final, and nothing is later than the newest
    // file the run created.
    if let (Some(newest), Some((_, created))) = (traced.view.newest(), traced.created.last())
        && (newest.is_final || newest.stamp.as_str() > created.as_str())
    {
        return Err(format!(
            "newest file {} is final or foreign\n{context}",
            newest.name
        ));
    }

    // The reader returns exactly the Journal_Lines the run appended, each once, in order,
    // from the files that still exist.
    let appended: Vec<String> = traced
        .appended
        .iter()
        .map(|(line, _)| line.clone())
        .collect();
    let has_remove = workload
        .steps
        .iter()
        .any(|step| matches!(step, Step::RemoveJournal));
    let read = traced.view.lines();
    let consistent = if has_remove {
        is_subsequence(&read, &appended)
    } else {
        read == appended
    };
    if !consistent {
        return Err(format!(
            "reader {read:?} but the run appended {appended:?}\n{context}"
        ));
    }
    let renames: Vec<String> = batch_renames(&traced.events)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    let mut unique = appended.clone();
    unique.sort();
    unique.dedup();
    if unique.len() != appended.len() || !is_subsequence(&appended, &renames) {
        return Err(format!(
            "appended {appended:?} is not a subsequence of the renames {renames:?}\n{context}"
        ));
    }
    if plan.is_empty() {
        if appended != renames {
            return Err(format!(
                "appended {appended:?}, renamed {renames:?}\n{context}"
            ));
        }
        let shutdown_at = workload
            .steps
            .iter()
            .position(|step| matches!(step, Step::Shutdown))
            .unwrap_or(workload.steps.len());
        let requested = workload.steps[..shutdown_at]
            .iter()
            .filter(|step| matches!(step, Step::RotateJournal))
            .count();
        if traced.created.len() < 1 + requested {
            return Err(format!(
                "{} files created for {requested} SIGHUP requests\n{context}",
                traced.created.len()
            ));
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// **Property 29: The finality rule never calls a file final while the writer can append
    /// to it**
    ///
    /// **Validates: Requirements 9.7, 9.9, 9.11, 9.16, 9.17, 9.19, 11.9**
    #[test]
    fn finality_rule_never_calls_an_appendable_file_final(
        steps in prop::collection::vec(step29(), 0..14),
        shutdown in any::<bool>(),
        rotation in any::<bool>(),
        plan in plan_strategy(
            vec![Op::CreateNew, Op::Write, Op::ReadDir, Op::SyncAll, Op::RenameNoReplace, Op::SyncDir],
            2,
        ),
    ) {
        let mut steps = steps;
        if shutdown {
            steps.push(Step::Shutdown);
        }
        let workload = workload_of(steps, rotation, false, 1);
        let result = check29(&workload, &plan);
        prop_assert!(result.is_ok(), "{}", result.unwrap_err());
    }
}

fn exchange(host: usize) -> Step {
    Step::Exchange {
        host,
        body: b"abc".to_vec(),
    }
}

/// Every `(Op, nth)` pair of a fixed scenario: the failure fires once, and the finality rule
/// holds after every call.
fn sweep(steps: Vec<Step>, rotation: bool) {
    let workload = workload_of(steps, rotation, false, 1);
    check29(&workload, &[]).unwrap();
    let clean = run_traced(&workload, &[]);
    let ops = [
        Op::CreateNew,
        Op::Write,
        Op::SyncAll,
        Op::ReadDir,
        Op::RenameNoReplace,
        Op::SyncDir,
        Op::RemoveFile,
    ];
    for op in ops {
        let total = clean.events.iter().filter(|ev| ev.op == op).count();
        for nth in 1..=total + 1 {
            check29(&workload, &[(op, nth)])
                .unwrap_or_else(|error| panic!("failure at ({op:?}, {nth}): {error}"));
        }
    }
}

#[test]
fn finality_holds_for_every_failure_point_across_a_rename_and_sighup() {
    sweep(
        vec![
            exchange(0),
            exchange(1),
            Step::RenameJournal,
            exchange(2),
            exchange(0),
            Step::RotateJournal,
            exchange(1),
            Step::Advance(Duration::from_secs(4000)),
            exchange(2),
            Step::Shutdown,
        ],
        true,
    );
}

#[test]
fn finality_holds_for_every_failure_point_across_a_removal_and_sighup() {
    sweep(
        vec![
            exchange(0),
            Step::RemoveJournal,
            exchange(1),
            Step::RotateJournal,
            exchange(2),
            Step::RotateJournal,
            exchange(0),
        ],
        false,
    );
}

/// Between the rename and SIGHUP the renamed file keeps every line; after SIGHUP it is final and
/// unchanged, and the reader returns both files' lines once, in order.
#[test]
fn renamed_file_keeps_receiving_lines_until_sighup() {
    let workload = workload_of(
        vec![
            exchange(0),
            Step::RenameJournal,
            exchange(1),
            exchange(2),
            Step::RotateJournal,
            exchange(0),
            Step::Shutdown,
        ],
        true,
        false,
        1,
    );
    check29(&workload, &[]).unwrap();
    let traced = run_traced(&workload, &[]);
    assert_eq!(traced.view.files.len(), 2);
    let (renamed, current) = (&traced.view.files[0], &traced.view.files[1]);
    assert!(renamed.name.ends_with(".log.1"), "{}", renamed.name);
    assert!(renamed.is_final && !current.is_final);
    assert_eq!(renamed.lines.len(), 3);
    assert_eq!(current.lines.len(), 1);
    assert!(renamed.stamp < current.stamp);
    let renames: Vec<String> = batch_renames(&traced.events)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(traced.view.lines(), renames);
}

/// Removing the only Journal_File before SIGHUP does not stop SIGHUP from creating the next
/// one, and later lines reach it.
#[test]
fn sighup_after_removal_creates_a_later_file_and_later_lines_reach_it() {
    let workload = workload_of(
        vec![
            exchange(0),
            Step::RemoveJournal,
            Step::RotateJournal,
            exchange(1),
            Step::Shutdown,
        ],
        true,
        false,
        1,
    );
    check29(&workload, &[]).unwrap();
    let traced = run_traced(&workload, &[]);
    let renames: Vec<String> = batch_renames(&traced.events)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    let newest = traced.view.newest().unwrap();
    assert_eq!(newest.lines, vec![renames[1].clone()]);
    assert!(traced.created.len() >= 2);
}

// ---------------------------------------------------------------------------------------------
// Property 29, handle order
// ---------------------------------------------------------------------------------------------

/// A `FileSystem` over `MemFs` that logs the attempts to create, the creations, the writes, and
/// the drops of handles, in order. `MemFs` itself does not log a drop.
#[derive(Clone)]
struct Spy {
    inner: MemFs,
    log: Arc<Mutex<Vec<String>>>,
}

struct SpyFile {
    inner: <MemFs as FileSystem>::File,
    name: String,
    log: Arc<Mutex<Vec<String>>>,
}

impl Spy {
    fn push(&self, event: String) {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event);
    }

    fn events(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl WritableFile for SpyFile {
    async fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(format!("write {}", self.name));
        self.inner.write_all(bytes).await
    }

    async fn sync_all(&mut self) -> io::Result<()> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(format!("sync {}", self.name));
        self.inner.sync_all().await
    }
}

impl Drop for SpyFile {
    fn drop(&mut self) {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(format!("drop {}", self.name));
    }
}

impl FileSystem for Spy {
    type File = SpyFile;
    type Lock = <MemFs as FileSystem>::Lock;

    async fn create_dir_all(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.inner.create_dir_all(path, mode).await
    }

    async fn create_new(&self, path: &Path, mode: u32) -> io::Result<Self::File> {
        let name = file_name(path);
        self.push(format!("attempt {name}"));
        let inner = self.inner.create_new(path, mode).await?;
        self.push(format!("create {name}"));
        Ok(SpyFile {
            inner,
            name,
            log: Arc::clone(&self.log),
        })
    }

    async fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.inner.read(path).await
    }

    async fn metadata(&self, path: &Path) -> io::Result<Option<FileMeta>> {
        self.inner.metadata(path).await
    }

    async fn link_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.link_no_replace(from, to).await
    }

    async fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.inner.remove_file(path).await
    }

    async fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.sync_dir(path).await
    }

    async fn create_dir(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.inner.create_dir(path, mode).await
    }

    async fn rename_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.rename_no_replace(from, to).await
    }

    async fn read_dir(&self, path: &Path) -> io::Result<Option<Vec<DirEntry>>> {
        self.inner.read_dir(path).await
    }

    async fn try_lock_exclusive(&self, path: &Path, mode: u32) -> io::Result<Option<Self::Lock>> {
        self.inner.try_lock_exclusive(path, mode).await
    }
}

/// The handle rules over a Spy log: a Journal_File's handle is dropped before the next one is
/// created (or even attempted), every write goes to the newest file created while its handle is
/// open, and no Journal_File is synced. `graceful` also requires every handle to be closed.
fn check_handle_order(events: &[String], graceful: bool) -> Result<(), String> {
    let mut newest: Option<&str> = None;
    let mut open: Option<&str> = None;
    for event in events {
        let Some((verb, name)) = event.split_once(' ') else {
            continue;
        };
        if !name.ends_with(".log") {
            continue;
        }
        match verb {
            "attempt" if open.is_some() => {
                return Err(format!(
                    "{name} attempted while {open:?} is open: {events:?}"
                ));
            }
            "create" => {
                newest = Some(name);
                open = Some(name);
            }
            "write" if newest != Some(name) || open != Some(name) => {
                return Err(format!(
                    "write to {name}; newest {newest:?}, open {open:?}: {events:?}"
                ));
            }
            "sync" => return Err(format!("sync of {name}: {events:?}")),
            "drop" => {
                if open != Some(name) {
                    return Err(format!("drop of {name} while {open:?} is open: {events:?}"));
                }
                open = None;
            }
            _ => {}
        }
    }
    if graceful && open.is_some() {
        return Err(format!(
            "handle {open:?} still open after shutdown: {events:?}"
        ));
    }
    Ok(())
}

async fn settle(handle: &SpoolHandle<Spy>) {
    handle.flush_for_test().await;
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    handle.flush_for_test().await;
}

/// Drives `steps` over a `Spy` and returns its events and whether the run shut down.
async fn drive_spy(
    steps: &[Step],
    rotation: bool,
    plan: &[(Op, usize)],
) -> Result<(Vec<String>, bool), String> {
    let inner = MemFs::new();
    for (op, nth) in plan {
        inner.fail_on(*op, *nth);
    }
    let spy = Spy {
        inner: inner.clone(),
        log: Arc::default(),
    };
    let clock = new_clock();
    let ids = Arc::new(IdGenerator::new(RunId::from_u128(1)));
    let mut config = workload::config(false);
    config.journal_rotation = rotation;
    let started = SpoolWriter::start(
        Arc::new(spy.clone()),
        Arc::new(clock.clone()),
        Some(config),
        Arc::clone(&ids),
        FIRST_PID,
    )
    .await;
    let mut handle = match started {
        Ok(Some(handle)) => Some(handle),
        Ok(None) => return Err("the writer is disabled".to_owned()),
        Err(_) => return Ok((spy.events(), false)),
    };
    let mut graceful = false;
    for step in steps {
        if matches!(step, Step::Shutdown) {
            if let Some(current) = handle.take() {
                current.shutdown().await;
                graceful = true;
            }
            break;
        }
        let Some(current) = handle.as_ref() else {
            break;
        };
        match step {
            Step::Exchange { host, body } => {
                let host =
                    NormalizedHost::from_normalized(HOSTS[*host % HOSTS.len()].as_bytes().to_vec());
                let body = &body[..body.len().min(usize::try_from(INLINE_LIMIT).unwrap())];
                current.append(workload::exchange(
                    &ids,
                    &clock,
                    host,
                    Payload::inline(body),
                ));
            }
            Step::RotateJournal => current.rotate_journal(),
            Step::RenameJournal => {
                if let Some(name) = journal_names(&inner)
                    .pop()
                    .filter(|name| name.ends_with(".log"))
                {
                    let _ = inner
                        .rename_no_replace(
                            &journal_dir().join(&name),
                            &journal_dir().join(format!("{name}.1")),
                        )
                        .await;
                }
            }
            Step::RemoveJournal => {
                if let Some(name) = journal_names(&inner).first() {
                    let _ = inner.remove_file(&journal_dir().join(name)).await;
                }
            }
            Step::Advance(by) => clock.advance(*by),
            _ => {}
        }
        settle(current).await;
    }
    drop(handle);
    Ok((spy.events(), graceful))
}

fn journal_names(fs: &MemFs) -> Vec<String> {
    let mut names: Vec<String> = fs
        .entries(&journal_dir())
        .iter()
        .map(|path| file_name(path))
        .collect();
    names.sort();
    names
}

fn check_spy(steps: &[Step], rotation: bool, plan: &[(Op, usize)]) -> Result<(), String> {
    let (result, log) = run_captured(drive_spy(steps, rotation, plan));
    let (events, graceful) = result?;
    check_handle_order(&events, graceful)
        .map_err(|error| format!("plan {plan:?}\nsteps {steps:?}\n{error}\n{log}"))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// **Property 29: The finality rule never calls a file final while the writer can append
    /// to it** (the handle of a file is dropped before the next one is created)
    ///
    /// **Validates: Requirements 9.9, 9.19**
    #[test]
    fn handle_is_dropped_before_the_next_journal_file_is_created(
        steps in prop::collection::vec(step29(), 0..14),
        shutdown in any::<bool>(),
        rotation in any::<bool>(),
        plan in plan_strategy(vec![Op::CreateNew, Op::Write, Op::ReadDir], 2),
    ) {
        let mut steps = steps;
        if shutdown {
            steps.push(Step::Shutdown);
        }
        let result = check_spy(&steps, rotation, &plan);
        prop_assert!(result.is_ok(), "{}", result.unwrap_err());
    }
}

#[test]
fn handle_order_holds_across_rotation_sighup_and_a_failed_append() {
    let steps = [
        exchange(0),
        Step::Advance(Duration::from_secs(4000)),
        exchange(1),
        Step::RotateJournal,
        exchange(2),
        Step::Shutdown,
    ];
    check_spy(&steps, true, &[]).unwrap();
    // Fail each of the first journal writes in turn: the failed file's handle goes first.
    for nth in 1..=6 {
        check_spy(&steps, true, &[(Op::Write, nth)]).unwrap();
    }
}
