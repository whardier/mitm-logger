//! Configuration tests that run the real `mitm-logger` binary.
//!
//! Covers Requirement 5 criteria 1 and 3 and Requirement 7 criterion 2 of the foundation spec.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

/// Exit status of a configuration failure.
const EXIT_CONFIG: i32 = 2;

/// An isolated environment: its own HOME and XDG_CONFIG_HOME, so no real user file is read.
struct Env {
    dir: TempDir,
}

impl Env {
    fn new() -> Env {
        Env {
            dir: tempfile::tempdir().expect("create temp dir"),
        }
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

fn toml_string(path: &Path) -> String {
    format!("\"{}\"", path_str(path))
}

/// Asserts a configuration failure that names every needle and prints nothing to stdout.
fn assert_config_failure(output: &Output, needles: &[&str]) {
    let err = stderr(output);
    assert_eq!(output.status.code(), Some(EXIT_CONFIG), "stderr: {err}");
    assert!(stdout(output).is_empty(), "stdout: {}", stdout(output));
    for needle in needles {
        assert!(err.contains(needle), "missing {needle:?} in: {err}");
    }
}

#[test]
fn flag_overrides_config_file_ca_path() {
    let env = Env::new();
    let flag_ca = env.path("flag-ca");
    let file_ca = env.path("file-ca");
    let config = env.write_config(&format!("[ca]\npath = {}\n", toml_string(&file_ca)));
    let config = path_str(&config);

    // The flag wins: init creates the CA at the flag path, not the file path.
    let init = env.run(&[
        "--config",
        config,
        "ca",
        "init",
        "--ca-path",
        path_str(&flag_ca),
    ]);
    assert_eq!(init.status.code(), Some(0), "{}", stderr(&init));
    assert!(flag_ca.join("ca-cert.pem").is_file());
    assert!(!file_ca.exists());

    // With the flag the CA is found; without it the Config_File path (no CA) is used.
    let with_flag = env.run(&[
        "--config",
        config,
        "ca",
        "fingerprint",
        "--ca-path",
        path_str(&flag_ca),
    ]);
    assert_eq!(with_flag.status.code(), Some(0), "{}", stderr(&with_flag));
    assert_eq!(stdout(&with_flag), stdout(&init));

    let without_flag = env.run(&["--config", config, "ca", "fingerprint"]);
    assert_eq!(without_flag.status.code(), Some(1));
    assert!(stderr(&without_flag).contains(path_str(&file_ca)));
}

#[test]
fn config_file_ca_path_applies_without_flag() {
    let env = Env::new();
    let file_ca = env.path("file-ca");
    let config = env.write_config(&format!("[ca]\npath = {}\n", toml_string(&file_ca)));
    let init = env.run(&["--config", path_str(&config), "ca", "init"]);
    assert_eq!(init.status.code(), Some(0), "{}", stderr(&init));
    assert!(file_ca.join("ca-key.pem").is_file());
}

#[test]
fn invalid_file_value_fails_even_when_a_flag_overrides_it() {
    // An invalid file value is reported even when a flag overrides the same setting.
    let env = Env::new();
    let ca = env.path("ca");
    let config = env.write_config("[log]\nlevel = \"loud\"\n");
    let output = env.run(&[
        "--config",
        path_str(&config),
        "--log-level",
        "info",
        "ca",
        "init",
        "--ca-path",
        path_str(&ca),
    ]);
    assert_config_failure(&output, &["log.level", "loud"]);
    assert!(!ca.exists());
}

#[test]
fn invalid_log_level_in_config_file_exits_two_naming_setting_and_value() {
    let env = Env::new();
    let config = env.write_config("[log]\nlevel = \"loud\"\n");
    let output = env.run(&["--config", path_str(&config), "ca", "fingerprint"]);
    assert_config_failure(&output, &["log.level", "loud"]);
}

#[test]
fn invalid_log_format_in_config_file_exits_two_naming_setting_and_value() {
    let env = Env::new();
    let config = env.write_config("[log]\nformat = \"xml\"\n");
    let output = env.run(&["--config", path_str(&config), "ca", "fingerprint"]);
    assert_config_failure(&output, &["log.format", "xml"]);
}

#[test]
fn relative_ca_path_exits_two_naming_setting_and_value() {
    let env = Env::new();
    let config = env.write_config("[ca]\npath = \"relative/ca\"\n");
    let output = env.run(&["--config", path_str(&config), "ca", "fingerprint"]);
    assert_config_failure(&output, &["ca.path", "relative/ca"]);
}

#[test]
fn unknown_key_exits_two_naming_the_key() {
    let env = Env::new();
    let config = env.write_config("[log]\ncolour = \"red\"\n");
    let output = env.run(&["--config", path_str(&config), "ca", "fingerprint"]);
    assert_config_failure(&output, &["colour"]);

    let config = env.write_config("socks_proxy = \"127.0.0.1:1080\"\n");
    let output = env.run(&["--config", path_str(&config), "ca", "fingerprint"]);
    assert_config_failure(&output, &["socks_proxy"]);
}

#[test]
fn missing_explicit_config_exits_two_naming_the_path() {
    let env = Env::new();
    let missing = env.path("absent.toml");
    let output = env.run(&["--config", path_str(&missing), "ca", "fingerprint"]);
    assert_config_failure(&output, &[path_str(&missing)]);
}

#[test]
fn missing_default_config_is_not_an_error() {
    let env = Env::new();
    let ca = env.path("ca");
    let output = env.run(&["ca", "init", "--ca-path", path_str(&ca)]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
}

#[test]
fn invalid_flag_value_exits_two_naming_flag_and_value() {
    let env = Env::new();
    let output = env.run(&["--log-level", "loud", "ca", "fingerprint"]);
    assert_config_failure(&output, &["--log-level", "loud"]);
}

#[test]
fn run_with_invalid_config_never_reaches_ca_load() {
    let env = Env::new();
    let ca = env.path("ca");

    // A valid CA exists, so reaching the CA load would log "ca loaded" and block on signals.
    let init = env.run(&["ca", "init", "--ca-path", path_str(&ca)]);
    assert_eq!(init.status.code(), Some(0), "{}", stderr(&init));
    let fingerprint = stdout(&init).trim().to_string();

    let config = env.write_config("[log]\nlevel = \"loud\"\n");
    let with_ca = env.run(&[
        "--config",
        path_str(&config),
        "--ca-path",
        path_str(&ca),
        "run",
    ]);
    assert_config_failure(&with_ca, &["log.level", "loud"]);
    assert!(!stderr(&with_ca).contains("ca loaded"));
    assert!(!stderr(&with_ca).contains(&fingerprint));

    // With no CA, a config failure still wins over the missing-CA failure (exit 1).
    let missing_ca = env.path("no-ca");
    let no_ca = env.run(&[
        "--config",
        path_str(&config),
        "--ca-path",
        path_str(&missing_ca),
    ]);
    assert_config_failure(&no_ca, &["log.level", "loud"]);
    assert!(!stderr(&no_ca).contains("ca init"));

    // Unknown key and missing explicit config on `run` behave the same.
    let unknown = env.write_config("bogus = 1\n");
    let output = env.run(&["--config", path_str(&unknown), "run"]);
    assert_config_failure(&output, &["bogus"]);
    let absent = env.path("absent.toml");
    let output = env.run(&["--config", path_str(&absent), "run"]);
    assert_config_failure(&output, &[path_str(&absent)]);
}
