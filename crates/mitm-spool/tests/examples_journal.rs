//! Example tests of Journal_File finality: an external removal does not stop appends, the
//! newest Journal_File is never final, and nothing is appended to an older Journal_File.
//!
//! **Validates: Requirements 9.17, 9.19**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use std::path::PathBuf;
use std::time::Duration;

use mitm_testkit::{Call, Op};
use support::crash::{check_journal_lines, check_ready_area, spool};
use support::journal_reader::read_journal;
use support::workload::{Outcome, Step, Workload, config, journal_dir, run, run_on};

fn workload(steps: Vec<Step>) -> Workload {
    Workload {
        config: config(false),
        steps,
    }
}

fn clean(outcome: &Outcome) {
    assert_eq!(outcome.start_error, None);
    assert!(!outcome.log.contains("ERROR"), "{}", outcome.log);
    assert!(!outcome.log.contains("WARN"), "{}", outcome.log);
}

/// The Journal_Files that the writer created, in creation order, with the index of the
/// `create_new` call in the call log.
fn created_journals(calls: &[Call]) -> Vec<(usize, PathBuf)> {
    calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.op == Op::CreateNew && call.path.parent() == Some(&journal_dir()))
        .map(|(index, call)| (index, call.path.clone()))
        .collect()
}

/// Asserts that no `write_all` goes to a Journal_File after the next one was created.
/// `MemFs` logs a write under the path the file was created with, so an external rename
/// does not hide it.
fn assert_no_append_to_older(calls: &[Call]) -> usize {
    let created = created_journals(calls);
    for pair in created.windows(2) {
        let (_, older) = &pair[0];
        let (newer_at, newer) = &pair[1];
        assert!(older < newer, "{older:?} must sort before {newer:?}");
        let late: Vec<&Call> = calls
            .iter()
            .skip(*newer_at)
            .filter(|call| call.op == Op::Write && call.path == *older)
            .collect();
        assert!(
            late.is_empty(),
            "write to {older:?} after {newer:?}: {late:?}"
        );
    }
    created.len()
}

fn names(outcome: &Outcome) -> Vec<String> {
    read_journal(&outcome.fs, spool())
        .files
        .iter()
        .map(|file| file.name.clone())
        .collect()
}

#[test]
fn old_journal_removed_externally() {
    let outcome = run(
        &workload(vec![
            Step::SessionClose { host: 0 },
            Step::RotateJournal,
            Step::RemoveJournal,
            Step::SessionClose { host: 1 },
            Step::SessionClose { host: 2 },
            Step::Shutdown,
        ]),
        None,
    );
    clean(&outcome);
    let created = created_journals(&outcome.calls);
    assert_eq!(created.len(), 2);
    let view = read_journal(&outcome.fs, spool());
    assert_eq!(
        view.files.len(),
        1,
        "the earlier file was removed: {view:?}"
    );
    let current = view.newest().unwrap();
    assert!(outcome.fs.contents(&created[0].1).is_none());
    assert!(current.name.ends_with(".log"));
    assert_eq!(
        current.lines.len(),
        2,
        "both later lines reach the current file"
    );
    let report = check_ready_area(&outcome.fs, spool()).unwrap();
    assert_eq!(report.batch_files.len(), 3);
    assert!(
        current
            .lines
            .iter()
            .all(|line| report.batch_files.contains(line))
    );
}

#[test]
fn newest_journal_is_never_final() {
    // One file: the newest, so not final, however many lines it holds or whether it is idle.
    let first = run(
        &workload(vec![
            Step::SessionClose { host: 0 },
            Step::SessionClose { host: 1 },
            Step::Shutdown,
        ]),
        None,
    );
    clean(&first);
    let view = read_journal(&first.fs, spool());
    assert_eq!(view.files.len(), 1);
    assert!(
        !view.newest().unwrap().is_final,
        "a stopped process is not final"
    );
    assert_eq!(view.files[0].lines.len(), 2);

    // SIGHUP: the older file becomes final, the new empty file is not.
    let hup = run(
        &workload(vec![Step::SessionClose { host: 0 }, Step::RotateJournal]),
        None,
    );
    clean(&hup);
    let view = read_journal(&hup.fs, spool());
    assert_eq!(view.files.len(), 2);
    assert!(view.files[0].is_final);
    assert_eq!(view.files[0].lines.len(), 1);
    assert!(!view.files[1].is_final);
    assert!(view.files[1].lines.is_empty());

    // Built-in rotation after one hour: the next line goes to a newer file.
    let aged = run(
        &workload(vec![
            Step::SessionClose { host: 0 },
            Step::Advance(Duration::from_secs(3600)),
            Step::SessionClose { host: 1 },
        ]),
        None,
    );
    clean(&aged);
    let view = read_journal(&aged.fs, spool());
    assert_eq!(view.files.len(), 2);
    assert!(view.files[0].is_final);
    assert!(!view.files[1].is_final);
    assert_eq!(view.files[1].lines.len(), 1);

    // A later run creates a newer file, which makes the file of the first run final.
    let again = run_on(
        first.fs.clone(),
        first.clock.clone(),
        &workload(vec![Step::SessionClose { host: 2 }, Step::Shutdown]),
        2,
        43,
    );
    clean(&again);
    let view = read_journal(&again.fs, spool());
    assert_eq!(view.files.len(), 2);
    assert!(view.files[0].is_final);
    assert!(!view.files[1].is_final);
    assert!(
        view.files[1].name.ends_with("_43.log"),
        "{}",
        view.files[1].name
    );
}

#[test]
fn renamed_journal_keeps_receiving_until_sighup() {
    let outcome = run(
        &workload(vec![
            Step::SessionClose { host: 0 },
            Step::RenameJournal,
            Step::SessionClose { host: 1 },
            Step::SessionClose { host: 2 },
        ]),
        None,
    );
    clean(&outcome);
    let view = read_journal(&outcome.fs, spool());
    assert_eq!(view.files.len(), 1);
    let renamed = &view.files[0];
    assert!(renamed.name.ends_with(".log.1"), "{}", renamed.name);
    assert_eq!(renamed.lines.len(), 3, "the open handle keeps appending");
    assert!(!renamed.is_final, "a rename is not the finality signal");

    let after = run(
        &workload(vec![
            Step::SessionClose { host: 0 },
            Step::RenameJournal,
            Step::SessionClose { host: 1 },
            Step::RotateJournal,
            Step::SessionClose { host: 2 },
        ]),
        None,
    );
    clean(&after);
    let view = read_journal(&after.fs, spool());
    assert_eq!(view.files.len(), 2);
    assert!(view.files[0].name.ends_with(".log.1"));
    assert!(view.files[0].is_final);
    assert_eq!(view.files[0].lines.len(), 2);
    assert_eq!(view.files[1].lines.len(), 1);
    assert_no_append_to_older(&after.calls);
}

#[test]
fn no_closing_line_is_written() {
    let outcome = run(
        &workload(vec![
            Step::SessionClose { host: 0 },
            Step::RotateJournal,
            Step::SessionClose { host: 1 },
            Step::Shutdown,
        ]),
        None,
    );
    clean(&outcome);
    let report = check_ready_area(&outcome.fs, spool()).unwrap();
    let view = read_journal(&outcome.fs, spool());
    assert_eq!(view.files.len(), 2);
    for file in &view.files {
        assert!(file.fragment.is_empty(), "{file:?}");
        assert!(
            file.lines
                .iter()
                .all(|line| report.batch_files.contains(line)),
            "only Journal_Lines: {file:?}"
        );
    }
    assert_eq!(view.lines().len(), report.batch_files.len());
    check_journal_lines(&outcome.fs, spool()).unwrap();
}

#[test]
fn no_append_to_older_journal() {
    // SIGHUP, with an external rename of the older file before it.
    let hup = run(
        &workload(vec![
            Step::SessionClose { host: 0 },
            Step::RenameJournal,
            Step::RotateJournal,
            Step::SessionClose { host: 1 },
            Step::RotateJournal,
            Step::SessionClose { host: 2 },
            Step::Shutdown,
        ]),
        None,
    );
    clean(&hup);
    assert_eq!(assert_no_append_to_older(&hup.calls), 3);
    let lines: Vec<usize> = read_journal(&hup.fs, spool())
        .files
        .iter()
        .map(|file| file.lines.len())
        .collect();
    assert_eq!(lines, vec![1, 1, 1]);

    // Built-in rotation by age.
    let aged = run(
        &workload(vec![
            Step::SessionClose { host: 0 },
            Step::Advance(Duration::from_secs(3600)),
            Step::SessionClose { host: 1 },
            Step::SessionClose { host: 2 },
            Step::Shutdown,
        ]),
        None,
    );
    clean(&aged);
    assert_eq!(assert_no_append_to_older(&aged.calls), 2);
    assert_eq!(names(&aged).len(), 2);

    // A later run: its file is created after the earlier run wrote its last line, and the
    // earlier run's file is never written again.
    let again = run_on(
        hup.fs.clone(),
        hup.clock.clone(),
        &workload(vec![Step::SessionClose { host: 0 }, Step::Shutdown]),
        2,
        43,
    );
    clean(&again);
    // The `MemFs` is shared, so its call log covers both runs.
    assert_eq!(assert_no_append_to_older(&again.fs.calls()), 4);
}
