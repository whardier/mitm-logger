//! Example tests of the Spool_Writer startup: the Spool root, directory creation and modes,
//! the same-filesystem check, the check file, the advisory lock, the empty-configuration case,
//! the tree grammar after a workload, and the deletion of earlier Staging_Files.
//!
//! **Validates: Requirements 1.1, 2.11, 2.12, 2.13, 2.15, 2.16, 2.17, 11.6**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mitm_ports::{FileSystem, WritableFile};
use mitm_record::ids::{IdGenerator, RunId};
use mitm_spool::SpoolWriter;
use mitm_spool::layout::{ReadyPath, is_staging_name, parse_ready_path};
use mitm_testkit::{MemFs, Op};
use support::crash::{check_journal_lines, check_ready_area, files_under, spool};
use support::log_capture::run_captured;
use support::workload::{Step, Workload, config, new_clock, run, run_on};

const FIRST_RUN: u128 = 1;
const PID: u32 = 42;

fn body(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect()
}

/// Creates `dir` with `mode` on `fs` through the Port.
fn seed_dir(fs: &MemFs, dir: &str, mode: u32) {
    let (result, _) = run_captured(fs.create_dir(Path::new(dir), mode));
    result.unwrap();
}

/// Creates the file `path` with `bytes` on `fs` through the Port.
fn seed_file(fs: &MemFs, path: &str, bytes: &[u8]) {
    let (result, _) = run_captured(async {
        let mut file = fs.create_new(Path::new(path), 0o600).await?;
        file.write_all(bytes).await?;
        file.sync_all().await
    });
    result.unwrap();
}

/// Every entry under the root with its contents (files) and mode, in path order.
fn snapshot(fs: &MemFs) -> Vec<(PathBuf, Option<Vec<u8>>, Option<u32>)> {
    fs.entries(Path::new("/"))
        .into_iter()
        .map(|path| {
            let contents = fs.contents(&path);
            let mode = fs.mode(&path);
            (path, contents, mode)
        })
        .collect()
}

fn mixed_steps(shutdown: bool) -> Vec<Step> {
    let mut steps = vec![
        Step::Exchange {
            host: 0,
            body: body(300),
        },
        Step::Exchange {
            host: 1,
            body: b"small".to_vec(),
        },
        Step::SessionClose { host: 2 },
        Step::Advance(Duration::from_secs(61)),
        Step::RotateJournal,
        Step::Exchange {
            host: 0,
            body: body(100),
        },
        Step::SessionClose { host: 0 },
    ];
    if shutdown {
        steps.push(Step::Shutdown);
    }
    steps
}

fn names_directly_under(fs: &MemFs, dir: &Path) -> BTreeSet<String> {
    fs.entries(dir)
        .into_iter()
        .filter(|path| path.parent() == Some(dir))
        .filter_map(|path| Some(path.file_name()?.to_str()?.to_owned()))
        .collect()
}

#[test]
fn spool_root_holds_only_tmp_ready_journal_lock() {
    for compression in [false, true] {
        let workload = Workload {
            config: config(compression),
            steps: mixed_steps(true),
        };
        let outcome = run(&workload, None);
        assert_eq!(outcome.start_error, None);
        let expected: BTreeSet<String> = ["tmp", "ready", "journal", "lock"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(names_directly_under(&outcome.fs, spool()), expected);
    }
}

#[test]
fn creates_missing_dirs_0700_and_nothing_above_spool() {
    // The parent exists with its own mode: it is neither created nor changed.
    let fs = MemFs::new();
    seed_dir(&fs, "/var", 0o755);
    seed_dir(&fs, "/var/data", 0o750);
    let mut cfg = config(false);
    cfg.path = PathBuf::from("/var/data/spool");
    let workload = Workload {
        config: cfg,
        steps: vec![Step::Shutdown],
    };
    let outcome = run_on(fs.clone(), new_clock(), &workload, FIRST_RUN, PID);
    assert_eq!(outcome.start_error, None);
    for dir in [
        "/var/data/spool",
        "/var/data/spool/tmp",
        "/var/data/spool/ready",
        "/var/data/spool/journal",
    ] {
        assert_eq!(fs.mode(Path::new(dir)), Some(0o700), "{dir}");
    }
    assert_eq!(fs.mode(Path::new("/var")), Some(0o755));
    assert_eq!(fs.mode(Path::new("/var/data")), Some(0o750));
    assert_eq!(
        fs.mode(Path::new("/var/data/spool/lock")),
        Some(0o600),
        "the lock file is owner read and write only"
    );

    // A missing parent is never created: startup fails and names the parent.
    let fs = MemFs::new();
    let mut cfg = config(false);
    cfg.path = PathBuf::from("/missing/spool");
    let workload = Workload {
        config: cfg,
        steps: vec![Step::Shutdown],
    };
    let outcome = run_on(fs.clone(), new_clock(), &workload, FIRST_RUN, PID);
    let error = outcome.start_error.expect("startup fails");
    assert!(error.contains("/missing"), "{error}");
    assert!(!fs.exists(Path::new("/missing")));
    assert!(!fs.exists(Path::new("/missing/spool")));
    assert!(snapshot(&fs).is_empty());

    // Existing directories keep their modes and existing files stay unchanged.
    let fs = MemFs::new();
    seed_dir(&fs, "/spool", 0o755);
    seed_dir(&fs, "/spool/tmp", 0o750);
    seed_file(&fs, "/spool/notes.txt", b"keep me");
    let workload = Workload {
        config: config(false),
        steps: vec![Step::Shutdown],
    };
    let outcome = run_on(fs.clone(), new_clock(), &workload, FIRST_RUN, PID);
    assert_eq!(outcome.start_error, None);
    assert_eq!(fs.mode(Path::new("/spool")), Some(0o755));
    assert_eq!(fs.mode(Path::new("/spool/tmp")), Some(0o750));
    assert_eq!(fs.mode(Path::new("/spool/ready")), Some(0o700));
    assert_eq!(fs.mode(Path::new("/spool/journal")), Some(0o700));
    assert_eq!(
        fs.contents(Path::new("/spool/notes.txt")),
        Some(b"keep me".to_vec())
    );
}

#[test]
fn cross_device_spool_fails() {
    let fs = MemFs::new();
    fs.set_device(Path::new("/spool/ready"), 2);
    let workload = Workload {
        config: config(false),
        steps: mixed_steps(true),
    };
    let outcome = run_on(fs.clone(), new_clock(), &workload, FIRST_RUN, PID);
    let error = outcome.start_error.expect("startup fails");
    assert!(error.contains("/spool/tmp"), "{error}");
    assert!(error.contains("/spool/ready"), "{error}");
    assert!(error.contains("different filesystems"), "{error}");
    assert!(outcome.sent.is_empty(), "no connection was accepted");
    assert!(files_under(&fs, spool(), "ready").is_empty());
    assert!(
        outcome
            .calls
            .iter()
            .all(|call| !matches!(call.op, Op::CreateNew | Op::RenameNoReplace | Op::Write)),
        "no file was created or moved: {:?}",
        outcome.calls
    );
}

#[test]
fn not_a_directory_and_check_file_failures() {
    // Each of the four directories exists as a file.
    for (target, parent) in [
        ("/spool", None),
        ("/spool/tmp", Some("/spool")),
        ("/spool/ready", Some("/spool")),
        ("/spool/journal", Some("/spool")),
    ] {
        let fs = MemFs::new();
        if let Some(parent) = parent {
            seed_dir(&fs, parent, 0o700);
        }
        seed_file(&fs, target, b"not a directory");
        let workload = Workload {
            config: config(false),
            steps: mixed_steps(true),
        };
        let outcome = run_on(fs.clone(), new_clock(), &workload, FIRST_RUN, PID);
        let error = outcome.start_error.expect("startup fails");
        assert!(error.contains(target), "{target}: {error}");
        assert!(outcome.sent.is_empty());
        assert!(files_under(&fs, spool(), "ready").is_empty(), "{target}");
        assert_eq!(
            fs.contents(Path::new(target)),
            Some(b"not a directory".to_vec()),
            "{target} is unchanged"
        );
    }

    // A directory that cannot be created.
    let fs = MemFs::new();
    fs.fail_on(Op::CreateDir, 1);
    let workload = Workload {
        config: config(false),
        steps: vec![Step::Shutdown],
    };
    let outcome = run_on(fs.clone(), new_clock(), &workload, FIRST_RUN, PID);
    let error = outcome.start_error.expect("startup fails");
    assert!(error.contains("/spool"), "{error}");

    // The check file cannot be created, written, synced, or deleted.
    for op in [Op::CreateNew, Op::Write, Op::SyncAll, Op::RemoveFile] {
        let fs = MemFs::new();
        fs.fail_on(op, 1);
        let workload = Workload {
            config: config(false),
            steps: mixed_steps(true),
        };
        let outcome = run_on(fs.clone(), new_clock(), &workload, FIRST_RUN, PID);
        let error = outcome.start_error.unwrap_or_default();
        assert!(error.contains("check file"), "{op:?}: {error}");
        assert!(error.contains("/spool/tmp/check_"), "{op:?}: {error}");
        assert!(outcome.sent.is_empty(), "{op:?}");
        assert!(files_under(&fs, spool(), "ready").is_empty(), "{op:?}");
        assert!(
            files_under(&fs, spool(), "journal").is_empty(),
            "{op:?}: no Journal_File before startup succeeds"
        );
    }
}

#[test]
fn second_process_exits_without_touching_the_spool() {
    let fs = MemFs::new();
    seed_dir(&fs, "/spool", 0o700);
    seed_dir(&fs, "/spool/tmp", 0o700);
    seed_dir(&fs, "/spool/ready", 0o700);
    seed_dir(&fs, "/spool/journal", 0o700);
    seed_file(
        &fs,
        &format!("/spool/tmp/batch_{:032x}_{:016x}.tmp", 7u128, 1u64),
        b"staged by the first process",
    );
    seed_file(
        &fs,
        "/spool/journal/20240102T030405.000000000Z_7.log",
        b"ready/a.example/http/20240102/03/04/b1.yaml\n",
    );
    // The first process created the lock file and holds its lock.
    seed_file(&fs, "/spool/lock", b"");
    fs.lock_held_elsewhere(Path::new("/spool/lock"));
    let before = snapshot(&fs);
    let seed_calls = fs.calls().len();

    let workload = Workload {
        config: config(false),
        steps: mixed_steps(true),
    };
    let outcome = run_on(fs.clone(), new_clock(), &workload, FIRST_RUN, PID);
    let error = outcome.start_error.expect("startup fails");
    assert!(error.contains("/spool"), "{error}");
    assert!(error.contains("lock"), "{error}");
    assert!(outcome.sent.is_empty());

    let calls = &outcome.calls[seed_calls..];
    let lock_attempt = calls
        .iter()
        .position(|call| call.op == Op::TryLockExclusive)
        .expect("the lock was tried");
    assert_eq!(
        lock_attempt + 1,
        calls.len(),
        "no call follows the lock attempt: {calls:?}"
    );
    assert!(
        calls[..lock_attempt]
            .iter()
            .all(|call| matches!(call.op, Op::CreateDir | Op::Metadata)),
        "only the Spool directory check precedes the lock: {calls:?}"
    );
    assert_eq!(snapshot(&fs), before, "the Spool is unchanged");
}

#[test]
fn tree_contains_only_allowed_entries() {
    for compression in [false, true] {
        for shutdown in [false, true] {
            let workload = Workload {
                config: config(compression),
                steps: mixed_steps(shutdown),
            };
            let outcome = run(&workload, None);
            assert_eq!(outcome.start_error, None);
            let fs = &outcome.fs;
            check_ready_area(fs, spool()).unwrap();
            check_journal_lines(fs, spool()).unwrap();
            let label = format!("compression={compression} shutdown={shutdown}");
            check_tree(fs, &label);
        }
    }
}

fn is_digits(text: &str, len: usize, below: u32) -> bool {
    text.len() == len
        && text.bytes().all(|b| b.is_ascii_digit())
        && text.parse::<u32>().is_ok_and(|value| value < below)
}

fn check_tree(fs: &MemFs, label: &str) {
    for path in fs.entries(spool()) {
        let relative = path.strip_prefix(spool()).unwrap();
        let parts: Vec<&str> = relative.iter().map(|part| part.to_str().unwrap()).collect();
        let is_file = fs.contents(&path).is_some();
        let text = parts.join("/");
        let ok = match parts.as_slice() {
            ["lock"] => is_file,
            ["tmp"] | ["ready"] | ["journal"] => !is_file,
            ["tmp", name] => is_file && is_staging_name(name),
            ["journal", name] => {
                is_file
                    && name.len() > 27
                    && name.ends_with(".log")
                    && name.as_bytes()[26] == b'_'
                    && name[..26].ends_with('Z')
            }
            ["ready", host] => {
                !is_file
                    && !host.is_empty()
                    && host.len() <= 255
                    && *host != "."
                    && *host != ".."
                    && host.bytes().all(|b| {
                        b.is_ascii_lowercase()
                            || b.is_ascii_digit()
                            || matches!(b, b'.' | b'-' | b'_')
                    })
            }
            ["ready", _, kind] => {
                !is_file && matches!(*kind, "http" | "ws" | "sse" | "session" | "payload")
            }
            ["ready", _, "payload", _] => {
                is_file && parse_ready_path(&text) == Some(ReadyPath::Payload)
            }
            ["ready", _, _, day] => !is_file && is_digits(day, 8, u32::MAX),
            ["ready", _, _, _, hour] => !is_file && is_digits(hour, 2, 24),
            ["ready", _, _, _, _, minute] => !is_file && is_digits(minute, 2, 60),
            ["ready", _, _, _, _, _, _] => {
                is_file && parse_ready_path(&text) == Some(ReadyPath::Batch)
            }
            _ => false,
        };
        assert!(ok, "{label}: unexpected entry {text} (file: {is_file})");
    }
}

#[test]
fn no_spool_path_no_access() {
    let fs = MemFs::new();
    let clock = new_clock();
    let ids = Arc::new(IdGenerator::new(RunId::from_u128(FIRST_RUN)));
    let (started, _) = run_captured(SpoolWriter::start(
        Arc::new(fs.clone()),
        Arc::new(clock),
        None,
        ids,
        PID,
    ));
    assert!(started.unwrap().is_none());
    assert!(fs.calls().is_empty(), "{:?}", fs.calls());
    assert!(snapshot(&fs).is_empty());
}

#[test]
fn earlier_staging_files_are_deleted() {
    let earlier_run = 7u128;
    let staging = [
        format!("batch_{earlier_run:032x}_{:016x}.tmp", 1u64),
        format!("batch_{earlier_run:032x}_{:016x}.tmp", 2u64),
        format!("spill_{earlier_run:032x}_{:016x}.tmp", 3u64),
        format!("manifest_{earlier_run:032x}_{:016x}.tmp", 4u64),
        format!("check_{earlier_run:032x}.tmp"),
    ];
    let others = ["notes.txt", "batch_not_a_staging_name.tmp", "partial.yaml"];
    let ready_file = "/spool/ready/a.example/http/20240102/03/04/kept.yaml";

    let fs = MemFs::new();
    seed_dir(&fs, "/spool", 0o700);
    seed_dir(&fs, "/spool/tmp", 0o700);
    seed_dir(&fs, "/spool/ready", 0o700);
    seed_dir(&fs, "/spool/journal", 0o700);
    for name in staging.iter().map(String::as_str).chain(others) {
        seed_file(&fs, &format!("/spool/tmp/{name}"), b"batch: half written");
    }
    for dir in [
        "/spool/ready/a.example",
        "/spool/ready/a.example/http",
        "/spool/ready/a.example/http/20240102",
        "/spool/ready/a.example/http/20240102/03",
        "/spool/ready/a.example/http/20240102/03/04",
    ] {
        seed_dir(&fs, dir, 0o700);
    }
    seed_file(&fs, ready_file, b"an earlier complete file");
    for name in &staging {
        assert!(is_staging_name(name), "{name}");
    }

    let workload = Workload {
        config: config(true),
        steps: mixed_steps(true),
    };
    let outcome = run_on(fs.clone(), new_clock(), &workload, FIRST_RUN, PID);
    assert_eq!(outcome.start_error, None);

    // Every earlier Staging_File is gone, and every other name is unchanged.
    for name in &staging {
        assert!(!fs.exists(&Path::new("/spool/tmp").join(name)), "{name}");
    }
    for name in others {
        assert_eq!(
            fs.contents(&Path::new("/spool/tmp").join(name)),
            Some(b"batch: half written".to_vec()),
            "{name}"
        );
    }
    let in_tmp = files_under(&fs, spool(), "tmp");
    assert!(
        in_tmp
            .iter()
            .all(|path| !is_staging_name(path.rsplit('/').next().unwrap())),
        "{in_tmp:?}"
    );

    // None of them was moved into, or completed in, the Ready_Area.
    for call in &outcome.calls {
        if let Some(to) = &call.to {
            let from = call.path.to_str().unwrap_or_default();
            assert!(
                !staging.iter().any(|name| from.ends_with(name.as_str())),
                "an earlier Staging_File was moved: {call:?} -> {to:?}"
            );
        }
    }
    let ready = files_under(&fs, spool(), "ready");
    for relative in &ready {
        let bytes = fs.contents(&spool().join(relative)).unwrap();
        assert_ne!(bytes, b"batch: half written".to_vec(), "{relative}");
    }
    assert_eq!(
        fs.contents(Path::new(ready_file)),
        Some(b"an earlier complete file".to_vec()),
        "an existing Ready_Area file is untouched"
    );
    let landed: Vec<&String> = ready
        .iter()
        .filter(|path| parse_ready_path(path) == Some(ReadyPath::Batch))
        .collect();
    // One kept file from before, plus one Batch_File per Record of this run.
    assert_eq!(landed.len(), 1 + outcome.sent.len(), "{landed:?}");
}
