//! Property 25: startup collection deletes only what manifests name.
//!
//! Feature: mitm-logger-spool, Property 25. Each case seeds a `MemFs` with a Tmp_Area that
//! holds Landing_Manifests, other Staging_Files, and non-Staging_File names, a Ready_Area with
//! existing Batch_Files, Payload_Files, and decoy files, and a Journal_File, then starts the
//! writer and checks the final tree and the call log against a model.
//!
//! The model: startup deletes exactly the existing files named by a complete (LF-terminated),
//! well-formed manifest line, then every Staging_File. Absent files, malformed paths, paths
//! with `..`, and an unterminated last line delete nothing. Startup lists only the Tmp_Area
//! and the Journal_Directory, reads only the manifests, and never reads a Journal_File.
//!
//! **Validates: Requirements 2.14, 7.4, 7.5, 9.13**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mitm_ports::{FileSystem, WritableFile};
use mitm_record::ids::{IdGenerator, RunId};
use mitm_spool::SpoolWriter;
use mitm_spool::layout::{ReadyPath, is_staging_name, parse_ready_path};
use mitm_testkit::{MemFs, Op};
use proptest::prelude::*;

mod support;

use support::log_capture::run_captured;
use support::workload::{config, new_clock};

const CASES: u32 = 64;
const PID: u32 = 7;
const OLD_RUN: u128 = 0xab;
const NEW_RUN: u128 = 1;

/// Well-formed Ready_Area paths that a manifest line may name.
const VALID: [&str; 6] = [
    "ready/a.example/http/20240102/03/04/b0.yaml",
    "ready/a.example/http/20240102/03/04/b1.yaml.zst",
    "ready/a.example/payload/r0_body.bin",
    "ready/a.example/payload/r1_body.bin",
    "ready/b.example/session/20240102/23/59/s0.yaml",
    "ready/b.example/payload/r2_body.bin",
];

/// Lines that are not well-formed: wrong shape, `..` components, absolute paths. Each names
/// an existing decoy file, or resolves to an existing valid file when `..` is followed.
const MALFORMED: [&str; 14] = [
    "",
    "/abs/path",
    "ready",
    "ready//a.example/payload/r0_body.bin",
    "ready/a.example/http/20240102/03/04/notes.txt",
    "ready/A.example/payload/r1_body.bin",
    "ready/a.example/http/20240102/03/04/../04/b0.yaml",
    "ready/a.example/../a.example/payload/r0_body.bin",
    "ready/../ready/a.example/payload/r1_body.bin",
    "./ready/a.example/payload/r0_body.bin",
    "lock",
    "tmp/keep.txt",
    "journal/00_1.log",
    "ready/a.example/http/20240102/03/04/b0.yaml/",
];

/// Existing files that are not well-formed Ready_Area names; startup must leave them.
const DECOYS: [&str; 3] = [
    "ready/a.example/http/20240102/03/04/notes.txt",
    "ready/A.example/payload/r1_body.bin",
    "ready/a.example/http/20240102/03/04/b0.yaml.bak",
];

/// Journal_File contents that startup must not read or change.
const JOURNAL_FILE: &str = "journal/00_1.log";

/// Tmp_Area names that are not in the Staging_File grammar.
fn non_staging() -> Vec<String> {
    vec![
        "notes.tmp".to_owned(),
        "batch_xyz.tmp".to_owned(),
        "batch_0_1.tmp".to_owned(),
        "manifest_x.tmp".to_owned(),
        format!("batch_{OLD_RUN:032X}_{:016x}.tmp", 1u64),
        format!("batch_{OLD_RUN:032x}_{:016x}.tmp.bak", 1u64),
        format!("check_{OLD_RUN:032x}_{:016x}.tmp", 1u64),
    ]
}

#[derive(Debug, Clone)]
enum Line {
    Valid(usize),
    Malformed(usize),
}

impl Line {
    fn text(&self) -> &'static str {
        match self {
            Line::Valid(i) => VALID[*i],
            Line::Malformed(i) => MALFORMED[*i],
        }
    }
}

#[derive(Debug, Clone)]
struct Manifest {
    lines: Vec<Line>,
    /// A last line without its LF.
    tail: Option<Line>,
}

impl Manifest {
    fn bytes(&self) -> Vec<u8> {
        let mut text = String::new();
        for line in &self.lines {
            text.push_str(line.text());
            text.push('\n');
        }
        if let Some(tail) = &self.tail {
            text.push_str(tail.text());
        }
        text.into_bytes()
    }
}

#[derive(Debug, Clone)]
struct Case {
    manifests: Vec<Manifest>,
    existing: Vec<bool>,
    other_staging: Vec<u8>,
    foreign: Vec<bool>,
}

fn line_strategy() -> impl Strategy<Value = Line> {
    prop_oneof![
        3 => (0..VALID.len()).prop_map(Line::Valid),
        2 => (0..MALFORMED.len()).prop_map(Line::Malformed),
    ]
}

fn case_strategy() -> impl Strategy<Value = Case> {
    let manifest = (
        prop::collection::vec(line_strategy(), 0..8),
        prop::option::of(line_strategy()),
    )
        .prop_map(|(lines, tail)| Manifest { lines, tail });
    (
        prop::collection::vec(manifest, 0..4),
        prop::collection::vec(any::<bool>(), VALID.len()),
        prop::collection::vec(0u8..3, 0..6),
        prop::collection::vec(any::<bool>(), non_staging().len()),
    )
        .prop_map(|(manifests, existing, other_staging, foreign)| Case {
            manifests,
            existing,
            other_staging,
            foreign,
        })
}

fn seed(fs: &MemFs, path: &Path, bytes: &[u8]) {
    let (result, _) = run_captured(async {
        if let Some(parent) = path.parent() {
            fs.create_dir_all(parent, 0o700).await?;
        }
        let mut file = fs.create_new(path, 0o600).await?;
        file.write_all(bytes).await?;
        file.sync_all().await
    });
    result.unwrap();
}

fn spool() -> &'static Path {
    Path::new("/spool")
}

fn tmp_file(name: &str) -> PathBuf {
    spool().join("tmp").join(name)
}

/// Every file under `dir`, with contents.
fn files(fs: &MemFs, dir: &str) -> BTreeMap<PathBuf, Vec<u8>> {
    fs.entries(&spool().join(dir))
        .into_iter()
        .filter_map(|path| Some((path.clone(), fs.contents(&path)?)))
        .collect()
}

/// Starts the writer on `fs`, shuts it down, and returns the start result text and the log.
fn start_and_stop(fs: &MemFs) -> (Result<(), String>, String) {
    let ids = Arc::new(IdGenerator::new(RunId::from_u128(NEW_RUN)));
    let (result, log) = run_captured(async {
        let started = SpoolWriter::start(
            Arc::new(fs.clone()),
            Arc::new(new_clock()),
            Some(config(false)),
            ids,
            PID,
        )
        .await;
        match started {
            Ok(Some(handle)) => {
                handle.shutdown().await;
                Ok(())
            }
            Ok(None) => Err("no writer".to_owned()),
            Err(error) => Err(error.to_string()),
        }
    });
    (result, log)
}

fn seed_directories(fs: &MemFs) {
    let (result, _) = run_captured(async {
        for dir in ["tmp", "ready", "journal"] {
            fs.create_dir_all(&spool().join(dir), 0o700).await?;
        }
        Ok::<(), std::io::Error>(())
    });
    result.unwrap();
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Feature: mitm-logger-spool, Property 25: Startup collection deletes only what
    /// manifests name.
    ///
    /// **Validates: Requirements 2.14, 7.4, 7.5, 9.13**
    #[test]
    fn startup_deletes_only_what_manifests_name(case in case_strategy()) {
        let fs = MemFs::new();
        seed_directories(&fs);
        for (i, path) in VALID.iter().enumerate() {
            if case.existing[i] {
                seed(&fs, &spool().join(path), path.as_bytes());
            }
        }
        for path in DECOYS {
            seed(&fs, &spool().join(path), path.as_bytes());
        }
        seed(&fs, &spool().join("tmp/keep.txt"), b"keep");
        seed(&fs, &spool().join(JOURNAL_FILE), b"ready/old/line\n");

        let mut manifest_names = Vec::new();
        for (i, manifest) in case.manifests.iter().enumerate() {
            let name = format!("manifest_{OLD_RUN:032x}_{:016x}.tmp", i as u64);
            seed(&fs, &tmp_file(&name), &manifest.bytes());
            manifest_names.push(name);
        }
        let mut staging_names = manifest_names.clone();
        for (i, kind) in case.other_staging.iter().enumerate() {
            let counter = 100 + i as u64;
            let name = match kind {
                0 => format!("batch_{OLD_RUN:032x}_{counter:016x}.tmp"),
                1 => format!("spill_{OLD_RUN:032x}_{counter:016x}.tmp"),
                _ => format!("check_{OLD_RUN:032x}.tmp"),
            };
            if !staging_names.contains(&name) {
                seed(&fs, &tmp_file(&name), b"half written");
                staging_names.push(name);
            }
        }
        for name in &staging_names {
            prop_assert!(is_staging_name(name), "{}", name);
        }
        let foreign: Vec<String> = non_staging()
            .into_iter()
            .zip(&case.foreign)
            .filter(|(_, keep)| **keep)
            .map(|(name, _)| name)
            .collect();
        for name in &foreign {
            prop_assert!(!is_staging_name(name), "{}", name);
            seed(&fs, &tmp_file(name), b"foreign");
        }

        // The model.
        let mut named: BTreeSet<&str> = BTreeSet::new();
        for manifest in &case.manifests {
            for line in &manifest.lines {
                if parse_ready_path(line.text()).is_some() {
                    named.insert(line.text());
                }
            }
        }
        let mut expected_ready: BTreeMap<PathBuf, Vec<u8>> = BTreeMap::new();
        for path in files(&fs, "ready").into_keys() {
            let relative = path.strip_prefix(spool()).unwrap().to_str().unwrap().to_owned();
            if !named.contains(relative.as_str()) {
                let contents = fs.contents(&path).unwrap();
                expected_ready.insert(path, contents);
            }
        }
        let journal_before = files(&fs, "journal");
        let calls_before = fs.calls().len();

        let (result, _log) = start_and_stop(&fs);
        prop_assert_eq!(result, Ok(()));

        // Exactly the named existing files are gone, every other Ready_Area file is intact.
        prop_assert_eq!(files(&fs, "ready"), expected_ready);

        // Tmp_Area: every Staging_File is gone, every other name is unchanged.
        let mut expected_tmp: BTreeSet<PathBuf> = foreign.iter().map(|n| tmp_file(n)).collect();
        expected_tmp.insert(tmp_file("keep.txt"));
        let actual_tmp: BTreeSet<PathBuf> = files(&fs, "tmp").into_keys().collect();
        prop_assert_eq!(actual_tmp, expected_tmp);
        for name in &foreign {
            prop_assert_eq!(fs.contents(&tmp_file(name)), Some(b"foreign".to_vec()));
        }

        // The earlier Journal_File is unchanged; the only new one is the writer's own.
        let journal_after = files(&fs, "journal");
        for (path, bytes) in &journal_before {
            prop_assert_eq!(journal_after.get(path), Some(bytes));
        }

        // The call log.
        let calls: Vec<_> = fs.calls().into_iter().skip(calls_before).collect();
        let tmp_dir = spool().join("tmp");
        let journal_dir = spool().join("journal");
        for call in calls.iter().filter(|call| call.op == Op::ReadDir) {
            prop_assert!(
                call.path == tmp_dir || call.path == journal_dir,
                "read_dir of {:?}", call.path
            );
        }
        let read: BTreeSet<PathBuf> = calls
            .iter()
            .filter(|call| call.op == Op::Read)
            .map(|call| call.path.clone())
            .collect();
        let expected_read: BTreeSet<PathBuf> =
            manifest_names.iter().map(|name| tmp_file(name)).collect();
        prop_assert_eq!(read, expected_read);
        for call in calls.iter().filter(|call| call.op == Op::RemoveFile) {
            let path = &call.path;
            if let Ok(relative) = path.strip_prefix(spool()) {
                let text = relative.to_str().unwrap();
                if text.starts_with("ready/") {
                    prop_assert!(
                        named.contains(text) && parse_ready_path(text).is_some(),
                        "removed {}", text
                    );
                } else {
                    prop_assert!(
                        path.parent() == Some(tmp_dir.as_path()),
                        "removed {}", text
                    );
                    let name = path.file_name().unwrap().to_str().unwrap();
                    prop_assert!(is_staging_name(name), "removed {}", name);
                }
            }
        }
    }

    /// A Staging_File that cannot be deleted is logged and startup continues.
    ///
    /// **Validates: Requirements 7.5**
    #[test]
    fn an_undeletable_staging_file_is_logged_and_startup_continues(
        count in 1usize..6,
        pick in any::<prop::sample::Index>(),
    ) {
        let fs = MemFs::new();
        seed_directories(&fs);
        let mut names: Vec<String> = (0..count)
            .map(|i| format!("batch_{OLD_RUN:032x}_{:016x}.tmp", i as u64))
            .collect();
        for name in &names {
            seed(&fs, &tmp_file(name), b"half written");
        }
        names.sort();
        let victim = pick.index(count);
        // Remove calls in order: the check file, then the Staging_Files in listing order.
        fs.fail_on(Op::RemoveFile, victim + 2);

        let (result, log) = start_and_stop(&fs);
        prop_assert_eq!(result, Ok(()));
        let remaining: Vec<PathBuf> = files(&fs, "tmp").into_keys().collect();
        prop_assert_eq!(remaining, vec![tmp_file(&names[victim])]);
        prop_assert!(log.contains(&names[victim]), "{}", log);
    }
}

#[test]
fn the_pool_is_consistent() {
    for path in VALID {
        assert!(parse_ready_path(path).is_some(), "{path}");
    }
    assert_eq!(parse_ready_path(VALID[2]), Some(ReadyPath::Payload));
    for path in MALFORMED.iter().chain(DECOYS.iter()) {
        assert!(parse_ready_path(path).is_none(), "{path:?}");
    }
}
