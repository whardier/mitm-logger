//! Property tests of Time_Bucket selection and sealing.
//!
//! **Property 10: Finalize_Time selection and rename retries**
//!
//! **Validates: Requirements 2.5, 3.1, 3.2, 3.3, 3.4**
//!
//! **Property 11: Sealed Time_Buckets receive nothing**
//!
//! **Validates: Requirements 3.5, 3.6**
//!
//! `MemFs` cannot remove a directory, so both properties run the writer over [`ConsumerFs`]:
//! a thin `FileSystem` that forwards to `MemFs` and, on a plan, hides a directory and
//! everything under it, as a Consumer that removes an empty Time_Bucket would. Property 10
//! also needs the clock readings in the same order as the Port calls, so [`LogClock`] scripts
//! each `Clock::now` and writes it to the same event log.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mitm_ports::{Clock, DirEntry, FileMeta, FileSystem, NormalizedHost, WritableFile};
use mitm_record::ids::{IdGenerator, RunId, SpoolTimestamp};
use mitm_record::payload::Payload;
use mitm_spool::{SpoolHandle, SpoolWriter};
use mitm_testkit::{Call, FakeClock, MemFile, MemFs, MemLock, Op};
use proptest::prelude::*;
use support::log_capture::run_captured;
use support::workload::{FIRST_PID, HOSTS, SPOOL, START_SECS, config, exchange, new_clock};

const CASES: u32 = 128;

/// The Seal_Grace_Period of the glossary.
const SEAL_GRACE: Duration = Duration::from_secs(5);

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------------------
// Dates, written independently of the code under test.
// ---------------------------------------------------------------------------------------

/// The days from 1970-01-01 to a civil date, by Howard Hinnant's algorithm.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The time since the epoch of a UTC calendar time.
fn at(
    year: i64,
    month: i64,
    day: i64,
    hour: u64,
    minute: u64,
    second: u64,
    nanos: u32,
) -> Duration {
    let days = u64::try_from(days_from_civil(year, month, day)).unwrap();
    Duration::new(days * 86_400 + hour * 3600 + minute * 60 + second, nanos)
}

/// The day, hour, and minute directory names that a time selects.
fn tail(time: Duration) -> [String; 3] {
    let text = SpoolTimestamp::from_duration(time).unwrap().render();
    [
        text[0..8].to_owned(),
        text[9..11].to_owned(),
        text[11..13].to_owned(),
    ]
}

/// The end of the UTC minute that contains `time`.
fn minute_end(time: Duration) -> Duration {
    Duration::from_secs((time.as_secs() / 60 + 1) * 60)
}

// ---------------------------------------------------------------------------------------
// The event log, the scripted clock, and the filesystem with a Consumer.
// ---------------------------------------------------------------------------------------

/// One Port event, in the order the writer made it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ev {
    /// A `Clock::now` reading and the value it returned.
    Clock(Duration),
    /// A filesystem call. `ok` is set when the call returns.
    Fs {
        op: Op,
        path: PathBuf,
        to: Option<PathBuf>,
        ok: bool,
    },
}

type Log = Arc<Mutex<Vec<Ev>>>;
type Tick = Arc<dyn Fn(&Call) + Send + Sync>;

#[derive(Debug)]
struct Script {
    items: VecDeque<Duration>,
    last: Option<Duration>,
}

/// A clock whose wall readings follow a script once armed. Each reading is logged.
struct LogClock {
    inner: FakeClock,
    log: Log,
    script: Mutex<Option<Script>>,
}

impl LogClock {
    fn new(log: Log) -> Self {
        LogClock {
            inner: new_clock(),
            log,
            script: Mutex::new(None),
        }
    }

    /// From now on `now` returns these values in order, then the last one for ever.
    fn arm(&self, readings: Vec<Duration>) {
        *locked(&self.script) = Some(Script {
            items: readings.into(),
            last: None,
        });
    }
}

impl Clock for LogClock {
    fn now(&self) -> SystemTime {
        let value = {
            let mut script = locked(&self.script);
            match script.as_mut() {
                Some(script) => {
                    let value = script
                        .items
                        .pop_front()
                        .or(script.last)
                        .unwrap_or(Duration::ZERO);
                    script.last = Some(value);
                    value
                }
                None => self
                    .inner
                    .now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default(),
            }
        };
        locked(&self.log).push(Ev::Clock(value));
        UNIX_EPOCH + value
    }

    fn monotonic(&self) -> Duration {
        self.inner.monotonic()
    }

    fn sleep(&self, duration: Duration) -> impl std::future::Future<Output = ()> + Send {
        self.inner.sleep(duration)
    }
}

/// `MemFs` plus a Consumer. `removals` maps the nth rename into the Ready_Area (counting
/// from 1) to a depth from 1 (Host_Directory) to 5 (minute directory): just before that
/// rename, the directory of that depth on its path and everything under it disappears.
/// A hidden directory is missing for `create_dir`, `sync_dir`, and rename, and `create_dir`
/// on it makes it exist again.
#[derive(Clone)]
struct ConsumerFs {
    inner: MemFs,
    log: Log,
    gone: Arc<Mutex<BTreeSet<PathBuf>>>,
    removals: Arc<BTreeMap<usize, usize>>,
    ready_renames: Arc<AtomicUsize>,
    /// Called once for every call that does not reach `MemFs`.
    tick: Tick,
}

impl ConsumerFs {
    fn new(inner: MemFs, log: Log, removals: BTreeMap<usize, usize>, tick: Tick) -> Self {
        ConsumerFs {
            inner,
            log,
            gone: Arc::default(),
            removals: Arc::new(removals),
            ready_renames: Arc::default(),
            tick,
        }
    }

    fn entry(&self, op: Op, path: &Path, to: Option<&Path>) -> usize {
        let mut log = locked(&self.log);
        log.push(Ev::Fs {
            op,
            path: path.to_path_buf(),
            to: to.map(Path::to_path_buf),
            ok: false,
        });
        log.len() - 1
    }

    fn exit<T>(&self, index: usize, result: io::Result<T>) -> io::Result<T> {
        if let Some(Ev::Fs { ok, .. }) = locked(&self.log).get_mut(index) {
            *ok = result.is_ok();
        }
        result
    }

    fn is_gone(&self, path: &Path) -> bool {
        locked(&self.gone).contains(path)
    }

    /// A call that the Consumer's removals decide, which never reaches `MemFs`.
    fn synthetic(
        &self,
        op: Op,
        path: &Path,
        to: Option<&Path>,
        result: io::Result<()>,
    ) -> io::Result<()> {
        let index = self.entry(op, path, to);
        (self.tick)(&Call {
            op,
            path: path.to_path_buf(),
            to: to.map(Path::to_path_buf),
        });
        self.exit(index, result)
    }

    fn remove_tree(&self, dir: &Path) {
        let mut gone = locked(&self.gone);
        gone.insert(dir.to_path_buf());
        gone.extend(self.inner.entries(dir));
    }
}

/// A file of [`ConsumerFs`] that logs its writes and syncs.
struct TraceFile {
    inner: MemFile,
    path: PathBuf,
    fs: ConsumerFs,
}

impl WritableFile for TraceFile {
    async fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let index = self.fs.entry(Op::Write, &self.path, None);
        let result = self.inner.write_all(bytes).await;
        self.fs.exit(index, result)
    }

    async fn sync_all(&mut self) -> io::Result<()> {
        let index = self.fs.entry(Op::SyncAll, &self.path, None);
        let result = self.inner.sync_all().await;
        self.fs.exit(index, result)
    }
}

fn not_found() -> io::Error {
    io::Error::from(io::ErrorKind::NotFound)
}

impl FileSystem for ConsumerFs {
    type File = TraceFile;
    type Lock = MemLock;

    async fn create_dir_all(&self, path: &Path, mode: u32) -> io::Result<()> {
        let index = self.entry(Op::CreateDirAll, path, None);
        let result = self.inner.create_dir_all(path, mode).await;
        self.exit(index, result)
    }

    async fn create_new(&self, path: &Path, mode: u32) -> io::Result<TraceFile> {
        let index = self.entry(Op::CreateNew, path, None);
        let result = self
            .inner
            .create_new(path, mode)
            .await
            .map(|inner| TraceFile {
                inner,
                path: path.to_path_buf(),
                fs: self.clone(),
            });
        self.exit(index, result)
    }

    async fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let index = self.entry(Op::Read, path, None);
        let result = self.inner.read(path).await;
        self.exit(index, result)
    }

    async fn metadata(&self, path: &Path) -> io::Result<Option<FileMeta>> {
        let index = self.entry(Op::Metadata, path, None);
        let result = self.inner.metadata(path).await;
        self.exit(index, result)
    }

    async fn link_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let index = self.entry(Op::LinkNoReplace, from, Some(to));
        let result = self.inner.link_no_replace(from, to).await;
        self.exit(index, result)
    }

    async fn remove_file(&self, path: &Path) -> io::Result<()> {
        let index = self.entry(Op::RemoveFile, path, None);
        let result = self.inner.remove_file(path).await;
        self.exit(index, result)
    }

    async fn sync_dir(&self, path: &Path) -> io::Result<()> {
        if self.is_gone(path) {
            return self.synthetic(Op::SyncDir, path, None, Err(not_found()));
        }
        let index = self.entry(Op::SyncDir, path, None);
        let result = self.inner.sync_dir(path).await;
        self.exit(index, result)
    }

    async fn create_dir(&self, path: &Path, mode: u32) -> io::Result<()> {
        if path.parent().is_some_and(|parent| self.is_gone(parent)) {
            return self.synthetic(Op::CreateDir, path, None, Err(not_found()));
        }
        let recreated = locked(&self.gone).remove(path);
        if recreated {
            return self.synthetic(Op::CreateDir, path, None, Ok(()));
        }
        let index = self.entry(Op::CreateDir, path, None);
        let result = self.inner.create_dir(path, mode).await;
        self.exit(index, result)
    }

    async fn rename_no_replace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let ready = Path::new(SPOOL).join("ready");
        if let Ok(relative) = to.strip_prefix(&ready) {
            let nth = self.ready_renames.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(depth) = self.removals.get(&nth) {
                let kept: PathBuf = relative.components().take(*depth).collect();
                self.remove_tree(&ready.join(kept));
            }
            if to.parent().is_some_and(|parent| self.is_gone(parent)) {
                return self.synthetic(Op::RenameNoReplace, from, Some(to), Err(not_found()));
            }
        }
        let index = self.entry(Op::RenameNoReplace, from, Some(to));
        let result = self.inner.rename_no_replace(from, to).await;
        self.exit(index, result)
    }

    async fn read_dir(&self, path: &Path) -> io::Result<Option<Vec<DirEntry>>> {
        let index = self.entry(Op::ReadDir, path, None);
        let result = self.inner.read_dir(path).await;
        self.exit(index, result)
    }

    async fn try_lock_exclusive(&self, path: &Path, mode: u32) -> io::Result<Option<MemLock>> {
        let index = self.entry(Op::TryLockExclusive, path, None);
        let result = self.inner.try_lock_exclusive(path, mode).await;
        self.exit(index, result)
    }
}

// ---------------------------------------------------------------------------------------
// Running the writer.
// ---------------------------------------------------------------------------------------

/// Waits until the writer has processed every command and its woken tasks have run.
async fn settle(handle: &SpoolHandle<ConsumerFs>) {
    handle.flush_for_test().await;
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    handle.flush_for_test().await;
}

fn host_of(index: usize) -> NormalizedHost {
    NormalizedHost::from_normalized(HOSTS[index % HOSTS.len()].as_bytes().to_vec())
}

/// One run of Property 10.
#[derive(Debug, Clone)]
struct Case {
    /// The values of `Clock::now` after startup, in order. The last one repeats.
    readings: Vec<Duration>,
    /// One `http_exchange` Record per entry, each its own Batch, for `HOSTS[host % 3]`.
    hosts: Vec<usize>,
    /// The Consumer's plan, see [`ConsumerFs`].
    removals: BTreeMap<usize, usize>,
    /// The Capture_Time of every Record, unrelated to the readings.
    capture_secs: u64,
}

struct Run {
    events: Vec<Ev>,
    log: String,
    fs: MemFs,
}

fn run_case(case: &Case) -> Run {
    let log: Log = Arc::default();
    let fs = MemFs::new();
    let consumer = ConsumerFs::new(
        fs.clone(),
        Arc::clone(&log),
        case.removals.clone(),
        Arc::new(|_: &Call| {}),
    );
    let clock = Arc::new(LogClock::new(Arc::clone(&log)));
    let ((), text) = run_captured(drive_case(consumer, clock, case));
    let events = locked(&log).clone();
    Run {
        events,
        log: text,
        fs,
    }
}

async fn drive_case(consumer: ConsumerFs, clock: Arc<LogClock>, case: &Case) {
    let ids = Arc::new(IdGenerator::new(RunId::from_u128(1)));
    let mut settings = config(false);
    // A rotation would read the clock again, and Property 10 follows the landing readings.
    settings.journal_rotation = false;
    let handle = SpoolWriter::start(
        Arc::new(consumer),
        Arc::clone(&clock),
        Some(settings),
        Arc::clone(&ids),
        FIRST_PID,
    )
    .await
    .expect("the writer starts")
    .expect("a Spool is configured");
    clock.arm(case.readings.clone());
    let capture = FakeClock::new(UNIX_EPOCH + Duration::from_secs(case.capture_secs));
    for host in &case.hosts {
        handle.append(exchange(
            &ids,
            &capture,
            host_of(*host),
            Payload::inline(b"ok"),
        ));
        settle(&handle).await;
    }
    handle.shutdown().await;
}

// ---------------------------------------------------------------------------------------
// The oracle of Property 10: Requirement 3 criteria 1 to 4 and Requirement 2 criterion 5,
// replayed over the event log.
// ---------------------------------------------------------------------------------------

#[derive(Debug)]
struct Landed {
    to: PathBuf,
    renames: usize,
}

#[derive(Debug, Default)]
struct Summary {
    /// Batch_Files whose rename succeeded.
    landed: Vec<Landed>,
    /// The rename attempts of each Batch that failed before a rename succeeded.
    failed: Vec<usize>,
}

#[derive(Debug, Default)]
struct Segment {
    selected: Option<Duration>,
    renames: usize,
}

/// Replays the landing of every Batch_File and checks each `create_dir` and rename against
/// the Time_Bucket that the rules select.
///
/// A landing starts at the `sync_all` of its Tmp_Area file, which ends the Batch's writes,
/// and ends at its successful rename or at the removal of its Landing_Manifest.
fn check_events(events: &[Ev]) -> Result<Summary, String> {
    let ready = Path::new(SPOOL).join("ready");
    let tmp_batch = format!("{SPOOL}/tmp/batch_");
    let tmp_manifest = format!("{SPOOL}/tmp/manifest_");
    let mut summary = Summary::default();
    let mut latest: Option<Duration> = None;
    let mut segment: Option<Segment> = None;
    // Whether the previous event was a reading that precedes a call.
    let mut free_reading = false;
    for event in events {
        match event {
            Ev::Clock(reading) => {
                free_reading = false;
                let Some(current) = segment.as_mut() else {
                    continue;
                };
                // Requirement 3 criterion 3: the latest Finalize_Time wins over a reading
                // that is earlier. The first reading of the run is used unchanged.
                let adjusted = latest.map_or(*reading, |latest| (*reading).max(latest));
                latest = Some(adjusted);
                match current.selected {
                    Some(selected) if adjusted <= minute_end(selected) + Duration::from_secs(1) => {
                        free_reading = true;
                    }
                    // Requirement 3 criteria 1 and 4: the first reading, or one more than
                    // 1 second after the end of the selected minute, selects a Time_Bucket.
                    _ => current.selected = Some(adjusted),
                }
            }
            Ev::Fs { op, path, to, ok } => {
                let free = std::mem::take(&mut free_reading);
                let path_text = path.to_string_lossy();
                let Some(current) = segment.as_mut() else {
                    if *op == Op::SyncAll && path_text.starts_with(&tmp_batch) {
                        segment = Some(Segment::default());
                    }
                    continue;
                };
                let ready_call = match op {
                    Op::CreateDir => path.starts_with(&ready),
                    Op::RenameNoReplace => to.as_ref().is_some_and(|to| to.starts_with(&ready)),
                    _ => false,
                };
                if ready_call {
                    if !free {
                        return Err(format!(
                            "{op:?} of {path:?} is not directly preceded by a clock reading"
                        ));
                    }
                    let selected = current.selected.ok_or("a call before any reading")?;
                    let want = tail(selected);
                    let target = if *op == Op::RenameNoReplace {
                        to.clone().ok_or("a rename without a destination")?
                    } else {
                        path.clone()
                    };
                    let relative: Vec<String> = target
                        .strip_prefix(&ready)
                        .map_err(|error| error.to_string())?
                        .components()
                        .map(|part| part.as_os_str().to_string_lossy().into_owned())
                        .collect();
                    if *op == Op::RenameNoReplace && relative.len() != 6 {
                        return Err(format!("unexpected destination {target:?}"));
                    }
                    for (index, part) in relative.iter().enumerate().skip(2).take(3) {
                        if *part != want[index - 2] {
                            return Err(format!(
                                "{op:?} of {target:?} is outside the Time_Bucket {want:?} of \
                                 the Finalize_Time {selected:?}"
                            ));
                        }
                    }
                    if *op == Op::RenameNoReplace {
                        current.renames += 1;
                        if current.renames > 3 {
                            return Err(format!(
                                "rename attempt {} for one Batch_File",
                                current.renames
                            ));
                        }
                        if *ok {
                            summary.landed.push(Landed {
                                to: target,
                                renames: current.renames,
                            });
                            segment = None;
                        }
                    }
                } else if *op == Op::RemoveFile && path_text.starts_with(&tmp_manifest) {
                    summary.failed.push(current.renames);
                    segment = None;
                }
            }
        }
    }
    Ok(summary)
}

fn check_case(case: &Case) -> Result<(), TestCaseError> {
    let run = run_case(case);
    let summary = check_events(&run.events).map_err(TestCaseError::fail)?;
    let failures = run.log.matches("batch failed").count();
    prop_assert_eq!(
        summary.landed.len() + summary.failed.len(),
        case.hosts.len(),
        "every Batch has one landing\n{}",
        run.log
    );
    // Finalize_Times never decrease, so successive Batch_Files land in non-decreasing
    // Time_Buckets, whatever the readings, the Batch_Open_Times, and the Capture_Times.
    let buckets: Vec<Vec<String>> = summary
        .landed
        .iter()
        .map(|landed| {
            let relative = landed
                .to
                .strip_prefix(Path::new(SPOOL).join("ready"))
                .unwrap();
            relative
                .components()
                .skip(2)
                .take(3)
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect()
        })
        .collect();
    prop_assert!(
        buckets.windows(2).all(|pair| pair[0] <= pair[1]),
        "Time_Buckets went back: {buckets:?}"
    );
    // A Batch that gave up before a rename succeeded used all 3 rename attempts.
    prop_assert!(
        summary.failed.iter().all(|renames| *renames == 3),
        "a Batch failed before using its 3 rename attempts: {:?}\n{}",
        summary.failed,
        run.log
    );
    // A Consumer that removes an empty directory loses no Record: the only failure is a
    // Batch that used all 3 rename attempts, and a Batch that landed is never failed by the
    // flush of a directory that an earlier attempt created and the Consumer removed.
    prop_assert_eq!(failures, summary.failed.len(), "{}", run.log);
    if case.removals.is_empty() {
        prop_assert_eq!(failures, 0, "{}", run.log);
        prop_assert_eq!(summary.landed.len(), case.hosts.len());
        for landed in &summary.landed {
            prop_assert!(run.fs.exists(&landed.to), "{:?} is missing", landed.to);
            prop_assert_eq!(landed.renames, 1);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Strategies.
// ---------------------------------------------------------------------------------------

/// Wall readings: a first reading near a minute edge, then small steps, backward jumps, and
/// jumps over minute boundaries, never before the start of the workload.
fn readings() -> impl Strategy<Value = Vec<Duration>> {
    let first = (
        0_u64..4,
        prop_oneof![
            Just(0_u64),
            Just(59_999_999_999),
            Just(60_000_000_000),
            Just(61_000_000_000),
            0_u64..120_000_000_000,
        ],
    );
    let delta = prop_oneof![
        3 => 0_i64..=2_000_000_000,
        2 => -120_000_000_000_i64..=0,
        2 => 0_i64..=120_000_000_000,
        1 => prop::sample::select(vec![
            -1_i64,
            1,
            999_999_999,
            1_000_000_000,
            1_000_000_001,
            60_000_000_000,
            -60_000_000_000,
        ]),
    ];
    (first, prop::collection::vec(delta, 4..=60)).prop_map(|((minutes, sub), deltas)| {
        let mut nanos = i64::try_from(minutes * 60_000_000_000 + sub).unwrap();
        let mut readings = vec![nanos];
        for delta in deltas {
            nanos = (nanos + delta).max(0);
            readings.push(nanos);
        }
        readings
            .into_iter()
            .map(|nanos| {
                Duration::from_secs(START_SECS)
                    + Duration::from_nanos(u64::try_from(nanos).unwrap())
            })
            .collect()
    })
}

/// The Consumer's plan: up to 4 removals, each before the nth rename, at a depth 1 to 5.
fn removals() -> impl Strategy<Value = BTreeMap<usize, usize>> {
    prop::collection::btree_map(1_usize..=8, 1_usize..=5, 0..=4)
}

fn cases(with_removals: bool) -> impl Strategy<Value = Case> {
    let plan = if with_removals {
        removals().boxed()
    } else {
        Just(BTreeMap::new()).boxed()
    };
    (
        readings(),
        prop::collection::vec(0_usize..3, 1..=5),
        plan,
        1_600_000_000_u64..1_900_000_000,
    )
        .prop_map(|(readings, hosts, removals, capture_secs)| Case {
            readings,
            hosts,
            removals,
            capture_secs,
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Without removals every Batch_File lands in the Time_Bucket of its Finalize_Time with
    /// one rename, whatever the readings do.
    #[test]
    fn finalize_time_selects_the_time_bucket(case in cases(false)) {
        check_case(&case)?;
    }

    /// With a Consumer removing directories before renames, no Batch_File makes more than
    /// 3 rename attempts, a Batch that gives up has made all 3, and every call stays in the
    /// bucket of its Finalize_Time.
    #[test]
    fn removed_directories_are_recreated_and_renames_are_bounded(case in cases(true)) {
        check_case(&case)?;
    }
}

// ---------------------------------------------------------------------------------------
// Examples of Property 10.
// ---------------------------------------------------------------------------------------

fn constant_case(reading: Duration, removals: &[(usize, usize)]) -> Case {
    Case {
        readings: vec![reading],
        hosts: vec![0],
        removals: removals.iter().copied().collect(),
        capture_secs: 1_700_000_000,
    }
}

fn ready_dir(tail: &str) -> PathBuf {
    Path::new(SPOOL)
        .join("ready")
        .join(HOSTS[0])
        .join("http")
        .join(tail)
}

/// Requirement 3 criterion 1: the three boundary examples, and the last second of a day.
#[test]
fn boundary_readings_select_their_minute() {
    let cases = [
        (at(2026, 3, 21, 14, 5, 59, 999_999_999), "20260321/14/05"),
        (at(2026, 3, 21, 14, 6, 0, 0), "20260321/14/06"),
        (at(2026, 3, 21, 23, 59, 59, 999_999_999), "20260321/23/59"),
        (at(2026, 3, 22, 0, 0, 0, 0), "20260322/00/00"),
    ];
    for (reading, bucket) in cases {
        let run = run_case(&constant_case(reading, &[]));
        let summary = check_events(&run.events).unwrap();
        assert_eq!(summary.landed.len(), 1, "{}", run.log);
        let landed = &summary.landed[0];
        assert_eq!(
            landed.to.parent().unwrap(),
            ready_dir(bucket),
            "{reading:?}"
        );
        assert_eq!(landed.renames, 1);
        assert!(run.fs.exists(&landed.to));
    }
}

/// Requirement 3 criterion 4: a reading more than 1 second after the end of the selected
/// minute moves the Batch_File to a new Time_Bucket, and that move is not a rename attempt.
#[test]
fn a_late_reading_changes_the_bucket_without_costing_an_attempt() {
    let early = at(2026, 3, 21, 14, 5, 30, 0);
    let late = at(2026, 3, 21, 14, 7, 30, 0);
    let case = Case {
        // The Batch_Open_Time, the first Finalize_Time, then a reading in a later minute.
        readings: vec![early, early, late],
        hosts: vec![0],
        removals: BTreeMap::new(),
        capture_secs: 1_700_000_000,
    };
    let run = run_case(&case);
    let summary = check_events(&run.events).unwrap();
    assert_eq!(summary.landed.len(), 1, "{}", run.log);
    assert_eq!(
        summary.landed[0].to.parent().unwrap(),
        ready_dir("20260321/14/07")
    );
    assert_eq!(summary.landed[0].renames, 1);
}

/// Requirement 3 criterion 4 at its edge: a reading exactly 1 second after the end of the
/// minute still uses it, and 1 nanosecond more selects the next minute.
#[test]
fn the_one_second_grace_is_exclusive() {
    let first = at(2026, 3, 21, 14, 5, 30, 0);
    for (second_reading, bucket) in [
        (at(2026, 3, 21, 14, 6, 1, 0), "20260321/14/05"),
        (at(2026, 3, 21, 14, 6, 1, 1), "20260321/14/06"),
    ] {
        let case = Case {
            readings: vec![first, first, second_reading],
            hosts: vec![0],
            removals: BTreeMap::new(),
            capture_secs: 1_700_000_000,
        };
        let run = run_case(&case);
        let summary = check_events(&run.events).unwrap();
        assert_eq!(summary.landed.len(), 1, "{}", run.log);
        assert_eq!(summary.landed[0].to.parent().unwrap(), ready_dir(bucket));
    }
}

/// Requirement 2 criterion 5 and Requirement 1 criterion 18: a directory removed before the
/// rename is created again, top down, and the rename is tried again.
#[test]
fn a_removed_day_directory_is_recreated() {
    let reading = at(2026, 3, 21, 14, 5, 30, 0);
    let run = run_case(&constant_case(reading, &[(1, 3)]));
    let summary = check_events(&run.events).unwrap();
    assert_eq!(summary.landed.len(), 1, "{}", run.log);
    assert_eq!(summary.landed[0].renames, 2);
    let failed_rename = run
        .events
        .iter()
        .position(|event| {
            matches!(
                event,
                Ev::Fs { op: Op::RenameNoReplace, ok: false, to: Some(to), .. }
                    if to.starts_with(Path::new(SPOOL).join("ready"))
            )
        })
        .expect("the first rename fails");
    let recreated: Vec<&PathBuf> = run.events[failed_rename..]
        .iter()
        .filter_map(|event| match event {
            Ev::Fs {
                op: Op::CreateDir,
                path,
                ok: true,
                ..
            } => Some(path),
            _ => None,
        })
        .collect();
    let expected = [
        ready_dir("20260321"),
        ready_dir("20260321/14"),
        ready_dir("20260321/14/05"),
    ];
    assert_eq!(recreated, expected.iter().collect::<Vec<_>>());
}

/// Requirement 2 criterion 5: the 3 attempts count renames made before a change of
/// Time_Bucket, and the Batch is then failed with nothing left in the Ready_Area.
#[test]
fn three_attempts_count_across_a_bucket_change() {
    let early = at(2026, 3, 21, 14, 5, 30, 0);
    let late = at(2026, 3, 21, 14, 7, 30, 0);
    // The open reading, the first Finalize_Time, 5 directory readings and the rename reading
    // of the first attempt, then every reading is in the later minute.
    let mut readings = vec![early; 8];
    readings.push(late);
    let case = Case {
        readings,
        hosts: vec![0],
        removals: [(1, 5), (2, 5), (3, 5)].into_iter().collect(),
        capture_secs: 1_700_000_000,
    };
    let run = run_case(&case);
    let summary = check_events(&run.events).unwrap();
    assert_eq!(summary.failed, vec![3], "{}", run.log);
    assert!(summary.landed.is_empty());
    assert_eq!(run.log.matches("batch failed").count(), 1, "{}", run.log);
    let renames: Vec<&PathBuf> = run
        .events
        .iter()
        .filter_map(|event| match event {
            Ev::Fs {
                op: Op::RenameNoReplace,
                to: Some(to),
                ..
            } if to.starts_with(Path::new(SPOOL).join("ready")) => Some(to),
            _ => None,
        })
        .collect();
    assert_eq!(renames.len(), 3);
    assert_eq!(renames[0].parent().unwrap(), ready_dir("20260321/14/05"));
    assert_eq!(renames[1].parent().unwrap(), ready_dir("20260321/14/07"));
    assert!(
        run.fs
            .entries(&Path::new(SPOOL).join("ready"))
            .iter()
            .all(|path| !path.to_string_lossy().ends_with(".yaml")),
        "a Batch_File of the failed Batch is in the Ready_Area"
    );
    assert!(run.fs.entries(&Path::new(SPOOL).join("tmp")).is_empty());
}

// ---------------------------------------------------------------------------------------
// Property 11.
// ---------------------------------------------------------------------------------------

/// One run of Property 11.
#[derive(Debug, Clone)]
struct SealCase {
    /// The wall time at the start, since the epoch.
    start: Duration,
    /// For each Record: the host and the time that passes before it, in milliseconds.
    steps: Vec<(usize, u64)>,
    /// The latency of the nth call of the run, in milliseconds, repeating.
    latencies: Vec<u64>,
    removals: BTreeMap<usize, usize>,
}

/// Runs `case` with a `MemFs::on_call` hook that advances the clock by the call's latency,
/// and returns every call with the wall time at which it completed.
fn run_sealed(case: &SealCase) -> (Vec<(Call, Duration)>, String) {
    let clock = FakeClock::new(UNIX_EPOCH + case.start);
    let fs = MemFs::new();
    let completions: Arc<Mutex<Vec<(Call, Duration)>>> = Arc::default();
    let counter = Arc::new(AtomicUsize::new(0));
    let latencies = case.latencies.clone();
    let tick: Tick = {
        let clock = clock.clone();
        let completions = Arc::clone(&completions);
        Arc::new(move |call: &Call| {
            let nth = counter.fetch_add(1, Ordering::SeqCst);
            let millis = latencies[nth % latencies.len()];
            clock.advance(Duration::from_millis(millis));
            let done = clock.now().duration_since(UNIX_EPOCH).unwrap();
            locked(&completions).push((call.clone(), done));
        })
    };
    {
        let tick = Arc::clone(&tick);
        fs.on_call(move |call| tick(call));
    }
    let consumer = ConsumerFs::new(fs, Arc::default(), case.removals.clone(), tick);
    let ((), text) = run_captured(drive_sealed(consumer, clock, case));
    let done = locked(&completions).clone();
    (done, text)
}

async fn drive_sealed(consumer: ConsumerFs, clock: FakeClock, case: &SealCase) {
    let ids = Arc::new(IdGenerator::new(RunId::from_u128(1)));
    let mut settings = config(false);
    settings.journal_rotation = false;
    let handle = SpoolWriter::start(
        Arc::new(consumer),
        Arc::new(clock.clone()),
        Some(settings),
        Arc::clone(&ids),
        FIRST_PID,
    )
    .await
    .expect("the writer starts")
    .expect("a Spool is configured");
    for (host, wait_ms) in &case.steps {
        // The clock only moves forward.
        clock.advance(Duration::from_millis(*wait_ms));
        handle.append(exchange(
            &ids,
            &clock,
            host_of(*host),
            Payload::inline(b"ok"),
        ));
        settle(&handle).await;
    }
    handle.shutdown().await;
}

/// The end of the minute, hour, or day that a `create_dir` or rename call is for, or `None`
/// for any other call.
fn sealing_deadline(call: &Call) -> Option<Duration> {
    let directory = match call.op {
        Op::CreateDir => call.path.as_path(),
        Op::RenameNoReplace => call.to.as_deref()?.parent()?,
        _ => return None,
    };
    let relative = directory
        .strip_prefix(Path::new(SPOOL).join("ready"))
        .ok()?;
    let parts: Vec<String> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    // host, kind, day, hour, minute: only the last three are time directories.
    let day = parts.get(2)?;
    let number = |text: &str| text.parse::<u64>().ok();
    let year = i64::try_from(number(&day[0..4])?).ok()?;
    let month = i64::try_from(number(&day[4..6])?).ok()?;
    let date = i64::try_from(number(&day[6..8])?).ok()?;
    let mut start = at(year, month, date, 0, 0, 0, 0);
    let mut length = 86_400;
    if let Some(hour) = parts.get(3) {
        start += Duration::from_secs(number(hour)? * 3600);
        length = 3600;
    }
    if let Some(minute) = parts.get(4) {
        start += Duration::from_secs(number(minute)? * 60);
        length = 60;
    }
    Some(start + Duration::from_secs(length))
}

fn seal_cases() -> impl Strategy<Value = SealCase> {
    let boundaries = vec![
        at(2026, 3, 22, 0, 0, 0, 0),
        at(2026, 3, 21, 15, 0, 0, 0),
        at(2026, 3, 21, 14, 6, 0, 0),
    ];
    let latency = prop_oneof![Just(0_u64), Just(4_000), Just(3_999), 0_u64..=4_000];
    (
        prop::sample::select(boundaries),
        0_u64..=130_000,
        prop::collection::vec((0_usize..3, 0_u64..=70_000), 1..=6),
        prop::collection::vec(latency, 1..=12),
        removals(),
    )
        .prop_map(|(boundary, back_ms, steps, latencies, removals)| SealCase {
            start: boundary - Duration::from_millis(back_ms),
            steps,
            latencies,
            removals,
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// With a clock that never goes back and calls that take at most 4 seconds, no
    /// `create_dir` or rename for a minute, hour, or day directory completes later than the
    /// Seal_Grace_Period after the end of that minute, hour, or day, including after a
    /// Consumer removed the directory just before the call.
    #[test]
    fn sealed_time_buckets_receive_nothing(case in seal_cases()) {
        let (completions, text) = run_sealed(&case);
        let mut checked = 0_usize;
        for (call, done) in &completions {
            let Some(end) = sealing_deadline(call) else {
                continue;
            };
            checked += 1;
            prop_assert!(
                *done <= end + SEAL_GRACE,
                "{:?} of {:?} completed at {:?}, after the end {:?} plus the grace period\n{}",
                call.op,
                call.to.as_ref().unwrap_or(&call.path),
                done,
                end,
                text
            );
        }
        // Every Record lands or fails, and each landing makes at least one such call.
        prop_assert!(checked > 0, "no time directory call was made\n{text}");
    }
}
