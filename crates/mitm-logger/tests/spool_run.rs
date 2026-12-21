//! Integration test that runs the real `mitm-logger` binary with a Spool path.
//!
//! Requirements 2.15, 7.7, 9.1, 9.9, 9.16, and 11.10 of the spool spec. The signals are sent
//! with the `kill` command, so no extra dependency is needed. Every child is killed on failure
//! and every wait has a timeout.
//!
//! `run` does not capture traffic yet, so a plain run writes no Batch_File and no Journal_Line.
//! The first test checks everything about the Journal_Files that does not need a line: their
//! names, their creation order, that SIGHUP creates the next file even after an external tool
//! renamed the current one, and that no file receives anything it should not. The second test
//! starts the binary built with the `test-support` feature (the self dev-dependency of
//! `Cargo.toml`) and uses its test-only hook (`src/test_hook.rs`) to land one synthetic
//! Batch_File on demand, so it can check that a renamed Journal_File receives the Journal_Line
//! of a later Batch_File until the SIGHUP, and that the new file receives the ones after it.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(20);
/// Length of the timestamp that starts a Journal_File name (Requirement 1 criterion 12).
const TIMESTAMP_LEN: usize = 26;

fn command(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mitm-logger"));
    command
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("xdg"))
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Kills and reaps the child when dropped, so a failing test never leaves a process behind.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_with_timeout(child: &mut Child) -> Result<ExitStatus, String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() >= deadline => {
                return Err("child did not exit before the timeout".to_string());
            }
            Ok(None) => thread::sleep(POLL),
            Err(error) => return Err(format!("wait failed: {error}")),
        }
    }
}

fn send_signal(child: &Child, name: &str) {
    let status = Command::new("kill")
        .arg(format!("-{name}"))
        .arg(child.id().to_string())
        .status()
        .expect("run kill");
    assert!(status.success(), "kill -{name} failed");
}

fn forward_lines<R: std::io::Read + Send + 'static>(reader: R) -> Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    receiver
}

/// Reads log lines until one contains `needle`, and returns every line read.
fn wait_for_line(lines: &Receiver<String>, needle: &str) -> Vec<String> {
    let deadline = Instant::now() + TIMEOUT;
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match lines.recv_timeout(left) {
            Ok(line) => {
                let found = line.contains(needle);
                seen.push(line);
                if found {
                    return seen;
                }
            }
            Err(error) => panic!("no `{needle}` entry ({error}); stderr so far: {seen:?}"),
        }
    }
}

fn init_ca(home: &Path, ca_dir: &str) {
    let output = command(home, &["--ca-path", ca_dir, "ca", "init"])
        .output()
        .expect("run ca init");
    assert!(output.status.success(), "ca init failed: {output:?}");
}

/// What a path holds: kind, size, and permission bits.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    is_dir: bool,
    len: u64,
    mode: u32,
}

/// Every path under `root`, relative to it, with its kind, size, and mode.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Entry> {
    fn walk(root: &Path, dir: &Path, into: &mut BTreeMap<PathBuf, Entry>) {
        for entry in std::fs::read_dir(dir).expect("read_dir") {
            let path = entry.expect("dir entry").path();
            let meta = std::fs::symlink_metadata(&path).expect("metadata");
            let relative = path.strip_prefix(root).expect("under root").to_path_buf();
            into.insert(
                relative,
                Entry {
                    is_dir: meta.is_dir(),
                    len: meta.len(),
                    mode: meta.permissions().mode() & 0o7777,
                },
            );
            if meta.is_dir() {
                walk(root, &path, into);
            }
        }
    }
    let mut into = BTreeMap::new();
    walk(root, root, &mut into);
    into
}

fn journal_names(spool: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(spool.join("journal"))
        .expect("read journal directory")
        .map(|entry| {
            entry
                .expect("journal entry")
                .file_name()
                .into_string()
                .expect("utf8 journal name")
        })
        .collect();
    names.sort();
    names
}

fn wait_for_journal_count(spool: &Path, count: usize) -> Vec<String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let names = journal_names(spool);
        if names.len() >= count {
            return names;
        }
        assert!(
            Instant::now() < deadline,
            "journal never held {count} files: {names:?}"
        );
        thread::sleep(POLL);
    }
}

/// Checks the name rule of Requirement 9 criterion 1: a 26-character timestamp, `_`, the pid
/// in decimal, and `.log`.
fn assert_journal_name(name: &str, pid: u32) {
    let suffix = format!("_{pid}.log");
    assert!(name.ends_with(&suffix), "{name} does not end in {suffix}");
    assert_eq!(
        name.len(),
        TIMESTAMP_LEN + suffix.len(),
        "{name} is not a {TIMESTAMP_LEN}-character timestamp plus {suffix}"
    );
    let timestamp = &name[..TIMESTAMP_LEN];
    assert!(
        timestamp.bytes().all(|byte| byte.is_ascii_graphic()),
        "{name} has a timestamp with a non-printable byte"
    );
}

fn file_bytes(path: &Path) -> Vec<u8> {
    std::fs::read(path).expect("read file")
}

#[test]
fn run_with_a_spool_path_keeps_the_journal_rules_across_sighup_and_sigterm() {
    let home = tempfile::tempdir().expect("tempdir");
    let ca_dir = home.path().join("ca");
    let ca_arg = ca_dir.to_str().expect("utf8 path");
    init_ca(home.path(), ca_arg);
    let spool = home.path().join("spool");
    let spool_arg = spool.to_str().expect("utf8 path");
    let args = ["--ca-path", ca_arg, "--spool-path", spool_arg, "run"];

    let mut first = ChildGuard(command(home.path(), &args).spawn().expect("spawn run"));
    let pid = first.0.id();
    let stderr = first.0.stderr.take().expect("stderr pipe");
    let lines = forward_lines(stderr);
    wait_for_line(&lines, "spool writer started");

    // Requirement 2 criterion 15's counterpart for the owner: the directories, the lock, and
    // one empty Journal_File created before anything else is accepted (Requirement 9.1).
    assert!(spool.join("tmp").is_dir(), "tmp directory is missing");
    assert!(spool.join("ready").is_dir(), "ready directory is missing");
    assert!(
        spool.join("journal").is_dir(),
        "journal directory is missing"
    );
    assert!(spool.join("lock").is_file(), "lock file is missing");
    let names = journal_names(&spool);
    assert_eq!(names.len(), 1, "expected one Journal_File: {names:?}");
    let first_name = names[0].clone();
    assert_journal_name(&first_name, pid);
    let first_path = spool.join("journal").join(&first_name);
    assert_eq!(
        std::fs::metadata(&first_path)
            .expect("journal metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600,
        "the Journal_File must be readable and writable by its owner only"
    );
    assert!(file_bytes(&first_path).is_empty(), "the new file is empty");

    // Requirement 2 criterion 15: a second process on the same Spool exits non-zero, names
    // the Spool path, and creates, modifies, and deletes nothing.
    let before = snapshot(&spool);
    let contended = command(home.path(), &args)
        .output()
        .expect("run second process");
    assert!(
        !contended.status.success(),
        "a second process on a locked Spool must fail: {contended:?}"
    );
    assert_ne!(contended.status.code(), Some(0));
    let stderr_text = String::from_utf8_lossy(&contended.stderr);
    assert!(
        stderr_text.contains(spool_arg),
        "the second process must log the Spool path: {stderr_text}"
    );
    assert_eq!(
        snapshot(&spool),
        before,
        "the second process must not change the Spool"
    );
    assert!(
        first.0.try_wait().expect("try_wait").is_none(),
        "the first process must keep running"
    );

    // An external tool renames the current Journal_File. The name keeps its timestamp prefix,
    // so the file is not final until a later one exists (Requirement 9 criterion 19).
    let renamed_name = format!("{first_name}.renamed");
    let renamed_path = spool.join("journal").join(&renamed_name);
    std::fs::rename(&first_path, &renamed_path).expect("rename the Journal_File");

    // SIGHUP: a second Journal_File with a later timestamp appears, although the first was
    // renamed (Requirement 9.9), and the process keeps running.
    send_signal(&first.0, "HUP");
    let names = wait_for_journal_count(&spool, 2);
    assert_eq!(names.len(), 2, "expected two Journal_Files: {names:?}");
    let second_name = names
        .iter()
        .find(|name| **name != renamed_name)
        .expect("a file that is not the renamed one")
        .clone();
    assert_journal_name(&second_name, pid);
    assert!(
        second_name[..TIMESTAMP_LEN] > first_name[..TIMESTAMP_LEN],
        "{second_name} must have a later timestamp than {first_name}"
    );
    assert!(second_name > renamed_name, "the new name must sort last");
    assert!(
        first.0.try_wait().expect("try_wait").is_none(),
        "SIGHUP must not stop the process"
    );
    assert!(
        spool.join("journal").join(&second_name).is_file(),
        "the second Journal_File is missing"
    );
    // No line was ever appended, so neither file holds a byte, and the first received nothing
    // after the second existed.
    assert!(file_bytes(&renamed_path).is_empty());
    assert!(file_bytes(&spool.join("journal").join(&second_name)).is_empty());

    // SIGTERM: exit 0, an empty Tmp_Area (Requirement 7.7), the Journal_Files unchanged, and
    // no third Journal_File.
    send_signal(&first.0, "TERM");
    let status = wait_with_timeout(&mut first.0).expect("exit after SIGTERM");
    assert_eq!(status.code(), Some(0), "SIGTERM exit status: {status:?}");
    let tmp_entries = std::fs::read_dir(spool.join("tmp"))
        .expect("read tmp")
        .count();
    assert_eq!(tmp_entries, 0, "the Tmp_Area must be empty after shutdown");
    assert_eq!(
        journal_names(&spool).len(),
        2,
        "shutdown must not create a Journal_File"
    );
    assert!(file_bytes(&renamed_path).is_empty());
    assert!(file_bytes(&spool.join("journal").join(&second_name)).is_empty());
}

/// The lines of a Journal_File, each with its LF removed. Fails when the bytes do not end in LF.
fn journal_lines(path: &Path) -> Vec<String> {
    let text = String::from_utf8(file_bytes(path)).expect("utf8 journal");
    assert!(
        text.is_empty() || text.ends_with('\n'),
        "a Journal_Line ends with LF: {text:?}"
    );
    text.lines().map(str::to_owned).collect()
}

/// Asks the hook to land one Batch_File and waits until `journal` holds `count` lines.
fn land_one_batch(trigger: &Path, journal: &Path, count: usize) -> Vec<String> {
    std::fs::write(trigger, b"").expect("create trigger file");
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let lines = journal_lines(journal);
        if lines.len() >= count {
            return lines;
        }
        assert!(
            Instant::now() < deadline,
            "{} never held {count} lines: {lines:?}",
            journal.display()
        );
        thread::sleep(POLL);
    }
}

#[test]
fn a_renamed_journal_file_receives_lines_until_sighup_and_the_new_file_after() {
    let home = tempfile::tempdir().expect("tempdir");
    let ca_dir = home.path().join("ca");
    let ca_arg = ca_dir.to_str().expect("utf8 path");
    init_ca(home.path(), ca_arg);
    let spool = home.path().join("spool");
    let spool_arg = spool.to_str().expect("utf8 path");
    let trigger = home.path().join("land-trigger");
    // One Record per Batch, so each triggered Record lands its own Batch_File at once.
    let args = [
        "--ca-path",
        ca_arg,
        "--spool-path",
        spool_arg,
        "--batch-record-limit",
        "1",
        "run",
    ];

    let mut child = command(home.path(), &args);
    child.env("MITM_LOGGER_TEST_LAND_TRIGGER", &trigger);
    let mut child = ChildGuard(child.spawn().expect("spawn run"));
    let lines = forward_lines(child.0.stderr.take().expect("stderr pipe"));
    wait_for_line(&lines, "spool writer started");

    let names = journal_names(&spool);
    assert_eq!(names.len(), 1, "expected one Journal_File: {names:?}");
    let first_name = names[0].clone();
    let first_path = spool.join("journal").join(&first_name);

    // An external tool renames the current file. The writer holds the open file, so a line
    // appended before the SIGHUP goes to the renamed file (Requirement 9 criterion 9).
    let renamed_name = format!("{first_name}.renamed");
    let renamed_path = spool.join("journal").join(&renamed_name);
    std::fs::rename(&first_path, &renamed_path).expect("rename the Journal_File");
    let before_hup = land_one_batch(&trigger, &renamed_path, 1);
    assert_eq!(before_hup.len(), 1, "one Batch_File so far: {before_hup:?}");
    let landed = &before_hup[0];
    assert!(
        landed.starts_with("ready/") && landed.ends_with(".yaml"),
        "unexpected Journal_Line {landed:?}"
    );
    assert!(
        spool.join(landed).is_file(),
        "the Journal_Line names a Batch_File that is not in the Ready_Area: {landed}"
    );
    assert!(
        !first_path.exists(),
        "the old name must not be recreated by the writer"
    );

    // SIGHUP: the next file appears, and the renamed file gets nothing more.
    send_signal(&child.0, "HUP");
    let names = wait_for_journal_count(&spool, 2);
    let second_name = names
        .iter()
        .find(|name| **name != renamed_name)
        .expect("a file that is not the renamed one")
        .clone();
    let second_path = spool.join("journal").join(&second_name);
    assert!(second_name > renamed_name, "the new name must sort last");
    assert!(
        journal_lines(&second_path).is_empty(),
        "the new file starts empty"
    );
    let after_hup = land_one_batch(&trigger, &second_path, 1);
    assert_eq!(
        after_hup.len(),
        1,
        "one line in the new file: {after_hup:?}"
    );
    assert_ne!(
        after_hup[0], before_hup[0],
        "the second line names a different Batch_File"
    );
    assert!(
        spool.join(&after_hup[0]).is_file(),
        "the second Batch_File is missing: {}",
        after_hup[0]
    );
    assert_eq!(
        journal_lines(&renamed_path),
        before_hup,
        "the renamed file receives nothing after the SIGHUP"
    );

    send_signal(&child.0, "TERM");
    let status = wait_with_timeout(&mut child.0).expect("exit after SIGTERM");
    assert_eq!(status.code(), Some(0), "SIGTERM exit status: {status:?}");
    assert_eq!(journal_lines(&renamed_path), before_hup);
    assert_eq!(journal_lines(&second_path), after_hup);
    assert_eq!(journal_names(&spool).len(), 2);
}
