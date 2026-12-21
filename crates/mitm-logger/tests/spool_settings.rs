//! Spool setting validation tests that run the real `mitm-logger` binary.
//!
//! Covers Requirement 4 criteria 12 and 15 and Requirement 2 criterion 13 of the spool spec.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

/// Exit status of a configuration failure.
const EXIT_CONFIG: i32 = 2;
/// Exit status of a runtime failure.
const EXIT_RUNTIME: i32 = 1;

/// One invalid spool setting: its Config_File table line, its flag, and what the message names.
struct Invalid {
    setting: &'static str,
    file_line: &'static str,
    flag: &'static str,
    flag_value: &'static str,
    value: &'static str,
}

const INVALID: &[Invalid] = &[
    Invalid {
        setting: "spool.batch_record_limit",
        file_line: "batch_record_limit = 0",
        flag: "--batch-record-limit=0",
        flag_value: "0",
        value: "0",
    },
    Invalid {
        setting: "spool.batch_record_limit",
        file_line: "batch_record_limit = 1000001",
        flag: "--batch-record-limit=1000001",
        flag_value: "1000001",
        value: "1000001",
    },
    Invalid {
        setting: "spool.batch_age_limit",
        file_line: "batch_age_limit = 0",
        flag: "--batch-age-limit=0",
        flag_value: "0",
        value: "0",
    },
    Invalid {
        setting: "spool.batch_age_limit",
        file_line: "batch_age_limit = 3601",
        flag: "--batch-age-limit=3601",
        flag_value: "3601",
        value: "3601",
    },
    Invalid {
        setting: "spool.batch_byte_limit",
        file_line: "batch_byte_limit = 0",
        flag: "--batch-byte-limit=0",
        flag_value: "0",
        value: "0",
    },
    Invalid {
        setting: "spool.batch_byte_limit",
        file_line: "batch_byte_limit = -7",
        flag: "--batch-byte-limit=-7",
        flag_value: "-7",
        value: "-7",
    },
    Invalid {
        setting: "spool.inline_payload_limit",
        file_line: "inline_payload_limit = -1",
        flag: "--inline-payload-limit=-1",
        flag_value: "-1",
        value: "-1",
    },
    Invalid {
        setting: "spool.session_batching",
        file_line: "session_batching = \"weekly\"",
        flag: "--session-batching=weekly",
        flag_value: "weekly",
        value: "weekly",
    },
];

/// An isolated environment with its own HOME, a valid CA, and a Spool path that must stay absent.
struct Env {
    dir: TempDir,
}

impl Env {
    /// Creates the environment and runs `ca init`, so that reaching the CA load would succeed.
    fn new() -> Env {
        let env = Env {
            dir: tempfile::tempdir().expect("create temp dir"),
        };
        let ca = env.path("ca");
        let init = env.run(&["ca", "init", "--ca-path", path_str(&ca)]);
        assert_eq!(init.status.code(), Some(0), "{}", stderr(&init));
        env
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write_config(&self, text: &str) -> PathBuf {
        let path = self.path("config.toml");
        fs::write(&path, text).expect("write config");
        path
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_mitm-logger"))
            .args(args)
            .env("HOME", self.dir.path())
            .env("XDG_CONFIG_HOME", self.path("xdg"))
            .stdin(Stdio::null())
            .output()
            .expect("run mitm-logger")
    }

    /// Every path below the environment directory, relative to it.
    fn listing(&self) -> BTreeSet<PathBuf> {
        let mut found = BTreeSet::new();
        collect(self.dir.path(), self.dir.path(), &mut found);
        found
    }
}

fn collect(root: &Path, dir: &Path, found: &mut BTreeSet<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("dir entry").path();
        found.insert(path.strip_prefix(root).expect("below root").to_path_buf());
        if path.is_dir() {
            collect(root, &path, found);
        }
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("utf-8 path")
}

/// Asserts exit 2, the message form that names the setting and value, no stdout, and no CA load.
fn assert_rejected(output: &Output, setting: &str, value: &str) {
    let err = stderr(output);
    assert_eq!(output.status.code(), Some(EXIT_CONFIG), "stderr: {err}");
    assert!(stdout(output).is_empty(), "stdout: {}", stdout(output));
    let expected = format!("invalid setting {setting} = \"{value}\"");
    assert!(err.contains(&expected), "missing {expected:?} in: {err}");
    assert!(!err.contains("ca loaded"), "CA was loaded: {err}");
    assert!(!err.contains("spool writer"), "Spool started: {err}");
}

/// Runs `run` with the CA, the given extra arguments, and a Spool path that does not exist, and
/// checks that nothing was created.
fn check_rejected(env: &Env, extra: &[&str], spool: &Path, setting: &str, value: &str) {
    let ca = env.path("ca");
    let before = env.listing();
    let mut args = vec!["--ca-path", path_str(&ca)];
    args.extend_from_slice(extra);
    args.push("run");
    let output = env.run(&args);
    assert_rejected(&output, setting, value);
    assert!(!spool.exists(), "Spool was created at {}", spool.display());
    assert_eq!(env.listing(), before, "files were created");
}

#[test]
fn invalid_spool_setting_from_a_flag_exits_two_and_creates_nothing() {
    for case in INVALID {
        let env = Env::new();
        let spool = env.path("spool");
        check_rejected(
            &env,
            &["--spool-path", path_str(&spool), case.flag],
            &spool,
            case.setting,
            case.flag_value,
        );
    }
}

#[test]
fn invalid_spool_setting_from_the_config_file_exits_two_and_creates_nothing() {
    for case in INVALID {
        let env = Env::new();
        let spool = env.path("spool");
        let config = env.write_config(&format!(
            "[spool]\npath = \"{}\"\n{}\n",
            path_str(&spool),
            case.file_line
        ));
        check_rejected(
            &env,
            &["--config", path_str(&config)],
            &spool,
            case.setting,
            case.value,
        );
    }
}

#[test]
fn invalid_spool_setting_is_rejected_with_batching_disabled_and_without_a_spool_path() {
    for case in INVALID {
        // Requirement 4 criterion 12: the limits are checked even where batching is disabled.
        let env = Env::new();
        let spool = env.path("spool");
        check_rejected(
            &env,
            &[
                "--spool-path",
                path_str(&spool),
                "--batching=false",
                case.flag,
            ],
            &spool,
            case.setting,
            case.flag_value,
        );

        // With no Spool path from any source, the values are still checked.
        let env = Env::new();
        let spool = env.path("spool");
        check_rejected(&env, &[case.flag], &spool, case.setting, case.flag_value);
    }
}

#[test]
fn invalid_config_file_value_is_rejected_even_when_a_flag_overrides_it() {
    let env = Env::new();
    let spool = env.path("spool");
    let config = env.write_config("[spool]\nbatch_age_limit = 3601\n");
    check_rejected(
        &env,
        &[
            "--config",
            path_str(&config),
            "--spool-path",
            path_str(&spool),
            "--batch-age-limit=30",
        ],
        &spool,
        "spool.batch_age_limit",
        "3601",
    );
}

#[test]
fn relative_spool_path_exits_two_from_a_flag_and_from_the_config_file() {
    let env = Env::new();
    let nowhere = env.path("not-created");
    check_rejected(
        &env,
        &["--spool-path", "relative/spool"],
        &nowhere,
        "spool.path",
        "relative/spool",
    );

    let env = Env::new();
    let nowhere = env.path("not-created");
    let config = env.write_config("[spool]\npath = \"relative/spool\"\n");
    check_rejected(
        &env,
        &["--config", path_str(&config)],
        &nowhere,
        "spool.path",
        "relative/spool",
    );
    assert!(!Path::new("relative/spool").exists());
}

#[test]
fn spool_path_that_is_a_file_exits_one_naming_the_path_and_the_cause() {
    let env = Env::new();
    let ca = env.path("ca");
    let blocker = env.path("spool");
    fs::write(&blocker, b"not a directory").expect("write blocker");

    let output = env.run(&[
        "--ca-path",
        path_str(&ca),
        "--spool-path",
        path_str(&blocker),
        "run",
    ]);
    let err = stderr(&output);
    assert_eq!(output.status.code(), Some(EXIT_RUNTIME), "stderr: {err}");
    assert!(stdout(&output).is_empty(), "stdout: {}", stdout(&output));
    assert!(err.contains(path_str(&blocker)), "no path in: {err}");
    assert!(err.contains("not a directory"), "no cause in: {err}");

    // The blocking file is left as it was, and nothing was created beside or inside it.
    assert_eq!(
        fs::read(&blocker).expect("read blocker"),
        b"not a directory"
    );
    assert!(!blocker.join("tmp").exists());
}
