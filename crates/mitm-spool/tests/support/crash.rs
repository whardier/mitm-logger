//! Kill-point sweeps and Ready_Area checkers.
//!
//! [`for_each_kill_point`] runs a workload once for every call index `n`, freezes the `MemFs`
//! after `n` calls (the in-memory form of killing the process there), and hands the crash
//! image to a closure. [`restart`] starts a new `SpoolWriter` on an image and shuts it down.
//! [`check_ready_area`] reads every Ready_Area file back through both YAML readers and the
//! Record decoder, and [`check_journal_lines`] checks that every Journal_Line names a file in
//! the Ready_Area.

use std::path::Path;

use mitm_record::record::Record;
use mitm_spool::layout::{ReadyPath, parse_ready_path};
use mitm_testkit::{CrashKind, MemFs};

use super::decode::{SpillFile, decode_record};
use super::journal_reader::read_journal;
use super::workload::{Outcome, SPOOL, Step, Workload, run, run_on};
use super::{yaml12_saphyr, yaml12_strict};

/// What `check_ready_area` found.
#[derive(Debug, Clone, Default)]
pub struct ReadyReport {
    /// The Spool-relative path of every Batch_File.
    pub batch_files: Vec<String>,
    /// The Spool-relative path of every Payload_File.
    pub payload_files: Vec<String>,
    /// Every decoded Record of every Batch_File, in path order.
    pub records: Vec<Record>,
}

/// The number of Port calls a workload makes when nothing is frozen.
pub fn total_calls(workload: &Workload) -> usize {
    run(workload, None).calls.len()
}

/// Runs `workload` with the `MemFs` frozen after each `n` in `0..=total` calls and calls
/// `check(n, outcome, image)` with the `kind` crash image taken afterwards.
pub fn for_each_kill_point(
    workload: &Workload,
    kind: CrashKind,
    mut check: impl FnMut(usize, &Outcome, MemFs),
) {
    let total = total_calls(workload);
    for n in 0..=total {
        let outcome = run(workload, Some(n));
        let image = outcome.fs.crash_image(kind);
        check(n, &outcome, image);
    }
}

/// Starts a new run on `image` with the settings of `workload`, shuts it down, and returns it.
/// The clock continues from the `previous` run, so the new Journal_File sorts after the old.
pub fn restart(image: MemFs, previous: &Outcome, workload: &Workload) -> Outcome {
    let again = Workload {
        config: workload.config.clone(),
        steps: vec![Step::Shutdown],
    };
    run_on(image, previous.clock.clone(), &again, 2, 43)
}

/// The Spool-relative paths of every file under `<spool>/<dir>`, in path order.
pub fn files_under(fs: &MemFs, spool: &Path, dir: &str) -> Vec<String> {
    fs.entries(&spool.join(dir))
        .into_iter()
        .filter(|path| fs.contents(path).is_some())
        .filter_map(|path| {
            let relative = path.strip_prefix(spool).ok()?;
            let parts: Option<Vec<&str>> = relative.iter().map(|part| part.to_str()).collect();
            Some(parts?.join("/"))
        })
        .collect()
}

/// Checks that every file in the Ready_Area is complete: it has a name of the grammar, a
/// Batch_File decompresses and parses with both readers into equal trees that decode, and
/// every Payload_File that a Record names exists with the stated length.
pub fn check_ready_area(fs: &MemFs, spool: &Path) -> Result<ReadyReport, String> {
    let mut report = ReadyReport::default();
    for relative in files_under(fs, spool, "ready") {
        match parse_ready_path(&relative) {
            Some(ReadyPath::Payload) => report.payload_files.push(relative),
            Some(ReadyPath::Batch) => {
                let records = read_batch(fs, spool, &relative)?;
                report.records.extend(records);
                report.batch_files.push(relative);
            }
            None => return Err(format!("{relative}: not a name the writer produces")),
        }
    }
    Ok(report)
}

fn read_batch(fs: &MemFs, spool: &Path, relative: &str) -> Result<Vec<Record>, String> {
    let bytes = fs
        .contents(&spool.join(relative))
        .ok_or_else(|| format!("{relative}: unreadable"))?;
    let plain = if relative.ends_with(".zst") {
        zstd::stream::decode_all(bytes.as_slice())
            .map_err(|error| format!("{relative}: zstd: {error}"))?
    } else {
        bytes
    };
    let text = std::str::from_utf8(&plain).map_err(|error| format!("{relative}: {error}"))?;
    let strict =
        yaml12_strict::parse_stream(&plain).map_err(|error| format!("{relative}: {error:?}"))?;
    let saphyr =
        yaml12_saphyr::parse_stream(text).map_err(|error| format!("{relative}: {error}"))?;
    if strict != saphyr {
        return Err(format!("{relative}: the two readers disagree"));
    }
    let reader = |path: &str| {
        fs.contents(&spool.join(path))
            .map(SpillFile::anonymous)
            .ok_or_else(|| format!("{path}: missing Payload_File"))
    };
    strict
        .iter()
        .map(|tree| decode_record(tree, &reader).map_err(|error| format!("{relative}: {error}")))
        .collect()
}

/// Checks that every complete Journal_Line is a Ready_Area path of the grammar and names a
/// file that is present.
pub fn check_journal_lines(fs: &MemFs, spool: &Path) -> Result<(), String> {
    for line in read_journal(fs, spool).lines() {
        if parse_ready_path(&line).is_none() {
            return Err(format!("journal line {line:?} is not a Ready_Area path"));
        }
        if fs.contents(&spool.join(&line)).is_none() {
            return Err(format!("journal line {line:?} names a missing file"));
        }
    }
    Ok(())
}

/// The workload Spool path as a `Path`.
pub fn spool() -> &'static Path {
    Path::new(SPOOL)
}
