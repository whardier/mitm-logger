//! Integration tests of `ca init`, `ca fingerprint`, and `ca export`, run against the real
//! binary and a temporary CA path (Requirement 7 criterion 1 of the foundation spec).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sha2::{Digest, Sha256};

const KEY_FILE: &str = "ca-key.pem";
const CERT_FILE: &str = "ca-cert.pem";

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ca: PathBuf,
}

fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_path_buf();
    let ca = root.join("ca");
    Env {
        _dir: dir,
        root,
        ca,
    }
}

/// Runs the binary with an empty config file so that no user configuration leaks in.
fn run(env: &Env, args: &[&str]) -> Output {
    let config = env.root.join("config.toml");
    if !config.exists() {
        fs::write(&config, "").expect("write config");
    }
    Command::new(env!("CARGO_BIN_EXE_mitm-logger"))
        .arg("--config")
        .arg(&config)
        .arg("--ca-path")
        .arg(&env.ca)
        .args(args)
        .output()
        .expect("run binary")
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf8 stderr")
}

/// Name, content, and mode of every entry of a directory.
fn snapshot(dir: &Path) -> BTreeMap<String, (Vec<u8>, u32)> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(dir).expect("read_dir") {
        let entry = entry.expect("entry");
        let path = entry.path();
        entries.insert(
            entry.file_name().to_string_lossy().into_owned(),
            (fs::read(&path).expect("read"), mode(&path)),
        );
    }
    entries
}

fn init_ok(env: &Env) -> String {
    let output = run(env, &["ca", "init"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    stdout(&output).trim_end().to_string()
}

fn assert_failed_quietly(output: &Output, expected_in_stderr: &str) {
    assert_eq!(output.status.code(), Some(1), "{}", stderr(output));
    assert!(output.stdout.is_empty(), "stdout: {}", stdout(output));
    let message = stderr(output);
    assert!(
        message.contains(expected_in_stderr),
        "stderr lacks {expected_in_stderr:?}: {message}"
    );
}

#[test]
fn init_creates_files_with_modes_and_prints_der_fingerprint() {
    let env = env();
    let printed = init_ok(&env);

    assert_eq!(mode(&env.ca), 0o700);
    assert_eq!(mode(&env.ca.join(KEY_FILE)), 0o600);
    assert_eq!(mode(&env.ca.join(CERT_FILE)), 0o644);
    assert_eq!(snapshot(&env.ca).len(), 2, "no temporary file remains");

    assert_eq!(printed.len(), 64);
    assert!(
        printed
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    );

    let der = run(&env, &["ca", "export", "--format", "der"]);
    assert_eq!(der.status.code(), Some(0));
    assert_eq!(hex(&Sha256::digest(&der.stdout)), printed);
}

#[test]
fn fingerprint_and_export_match_init() {
    let env = env();
    let printed = init_ok(&env);

    let fingerprint = run(&env, &["ca", "fingerprint"]);
    assert_eq!(fingerprint.status.code(), Some(0));
    assert_eq!(stdout(&fingerprint), format!("{printed}\n"));

    let cert_on_disk = fs::read_to_string(env.ca.join(CERT_FILE)).expect("cert");
    let pem = run(&env, &["ca", "export"]);
    assert_eq!(pem.status.code(), Some(0));
    // The export uses CRLF line endings and the stored file uses LF; the content is the same.
    assert_eq!(
        stdout(&pem).replace("\r\n", "\n"),
        cert_on_disk.replace("\r\n", "\n")
    );
    assert!(stdout(&pem).contains("BEGIN CERTIFICATE"));
    assert!(!stdout(&pem).contains("PRIVATE KEY"));

    let der = run(&env, &["ca", "export", "--format", "der"]);
    assert_eq!(der.status.code(), Some(0));
    assert_eq!(der.stdout.first(), Some(&0x30));
    assert!(
        !String::from_utf8_lossy(&der.stdout).contains("PRIVATE KEY"),
        "DER export holds no key"
    );
}

#[test]
fn export_to_file_matches_stdout_and_overwrites() {
    let env = env();
    init_ok(&env);
    let target = env.root.join("exported.pem");
    fs::write(&target, b"old contents").expect("seed");
    let target_arg = target.to_str().expect("utf8 path");

    let file_run = run(&env, &["ca", "export", target_arg]);
    assert_eq!(file_run.status.code(), Some(0), "{}", stderr(&file_run));
    assert!(file_run.stdout.is_empty());
    let from_stdout = run(&env, &["ca", "export"]).stdout;
    assert_eq!(fs::read(&target).expect("read"), from_stdout);
    assert!(
        !fs::read_to_string(&target)
            .expect("read")
            .contains("PRIVATE KEY")
    );

    let der_target = env.root.join("exported.der");
    let der_arg = der_target.to_str().expect("utf8 path");
    let der_run = run(&env, &["ca", "export", "--format", "der", der_arg]);
    assert_eq!(der_run.status.code(), Some(0), "{}", stderr(&der_run));
    let der_stdout = run(&env, &["ca", "export", "--format", "der"]).stdout;
    assert_eq!(fs::read(&der_target).expect("read"), der_stdout);
}

#[test]
fn no_ca_fails_for_fingerprint_and_export_and_creates_nothing() {
    let env = env();
    let target = env.root.join("exported.pem");
    let target_arg = target.to_str().expect("utf8 path");

    let fingerprint = run(&env, &["ca", "fingerprint"]);
    assert_failed_quietly(&fingerprint, env.ca.to_str().expect("utf8 path"));
    assert!(stderr(&fingerprint).contains("mitm-logger ca init"));

    let export = run(&env, &["ca", "export"]);
    assert_failed_quietly(&export, env.ca.to_str().expect("utf8 path"));

    let export_file = run(&env, &["ca", "export", target_arg]);
    assert_failed_quietly(&export_file, "mitm-logger ca init");
    assert!(!target.exists());
    assert!(!env.ca.exists(), "only `ca init` generates a CA");
}

#[test]
fn one_file_only_fails_and_leaves_files_unchanged() {
    for keep in [KEY_FILE, CERT_FILE] {
        let env = env();
        init_ok(&env);
        let other = if keep == KEY_FILE {
            CERT_FILE
        } else {
            KEY_FILE
        };
        fs::remove_file(env.ca.join(other)).expect("remove");
        let before = snapshot(&env.ca);

        for args in [&["ca", "fingerprint"][..], &["ca", "export"][..]] {
            let output = run(&env, args);
            assert_failed_quietly(&output, env.ca.to_str().expect("utf8 path"));
            assert_eq!(snapshot(&env.ca), before);
        }

        let init = run(&env, &["ca", "init"]);
        assert_failed_quietly(&init, keep);
        assert_eq!(snapshot(&env.ca), before);
    }
}

#[test]
fn key_with_group_or_other_access_fails_naming_the_file() {
    let env = env();
    init_ok(&env);
    let key = env.ca.join(KEY_FILE);
    fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).expect("chmod");
    let before = snapshot(&env.ca);

    for args in [&["ca", "fingerprint"][..], &["ca", "export"][..]] {
        let output = run(&env, args);
        assert_failed_quietly(&output, key.to_str().expect("utf8 path"));
        assert!(stderr(&output).contains("644"), "{}", stderr(&output));
        assert_eq!(snapshot(&env.ca), before);
    }
    assert_eq!(mode(&key), 0o644);
}

#[test]
fn init_with_existing_ca_fails_and_leaves_files_unchanged() {
    let env = env();
    init_ok(&env);
    let before = snapshot(&env.ca);

    let output = run(&env, &["ca", "init"]);
    assert_failed_quietly(&output, env.ca.to_str().expect("utf8 path"));
    assert_eq!(snapshot(&env.ca), before);
}

#[test]
fn failed_init_names_the_path_and_leaves_no_temporary_file() {
    let env = env();
    // The CA directory's parent is a regular file, so creating the directory fails.
    let blocker = env.root.join("blocker");
    fs::write(&blocker, b"not a directory").expect("blocker");
    let ca = blocker.join("ca");
    let output = Command::new(env!("CARGO_BIN_EXE_mitm-logger"))
        .arg("--config")
        .arg(env.root.join("absent-config.toml"))
        .arg("--ca-path")
        .arg(&ca)
        .args(["ca", "init"])
        .output()
        .expect("run binary");
    // The explicit config path is missing, which is a usage error; use an existing one instead.
    assert_eq!(output.status.code(), Some(2));

    let config = env.root.join("config.toml");
    fs::write(&config, "").expect("config");
    let output = Command::new(env!("CARGO_BIN_EXE_mitm-logger"))
        .arg("--config")
        .arg(&config)
        .arg("--ca-path")
        .arg(&ca)
        .args(["ca", "init"])
        .output()
        .expect("run binary");
    assert_failed_quietly(&output, ca.to_str().expect("utf8 path"));
    assert_eq!(fs::read(&blocker).expect("read"), b"not a directory");
    assert!(!ca.exists());

    // A failure after the directory exists (read-only directory) leaves no temporary file either.
    let locked = env.root.join("locked");
    fs::create_dir(&locked).expect("mkdir");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).expect("chmod");
    let writable_anyway = fs::write(locked.join("probe"), b"").is_ok();
    if !writable_anyway {
        let output = Command::new(env!("CARGO_BIN_EXE_mitm-logger"))
            .arg("--config")
            .arg(&config)
            .arg("--ca-path")
            .arg(&locked)
            .args(["ca", "init"])
            .output()
            .expect("run binary");
        assert_failed_quietly(&output, locked.to_str().expect("utf8 path"));
        assert!(snapshot(&locked).is_empty(), "no temporary file remains");
    }
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).expect("chmod back");
}

/// Runs `run` and kills it after a deadline, so a regression that starts serving fails the test
/// instead of hanging it.
fn run_startup(env: &Env) -> Output {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let config = env.root.join("config.toml");
    if !config.exists() {
        fs::write(&config, "").expect("write config");
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_mitm-logger"))
        .arg("--config")
        .arg(&config)
        .arg("--ca-path")
        .arg(&env.ca)
        .arg("run")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn run");
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().expect("try_wait").is_none() {
        if Instant::now() > deadline {
            child.kill().expect("kill");
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().expect("collect output")
}

/// Asserts that `ca fingerprint`, `ca export`, `ca export <file>`, and `run` each fail with
/// status 1, empty standard output, and a message holding every expected fragment, and that the
/// CA directory is unchanged.
fn assert_unusable_ca(env: &Env, expected: &[&str]) {
    let before = snapshot(&env.ca);
    let target = env.root.join("exported.pem");
    let target_arg = target.to_str().expect("utf8 path");
    let outputs = [
        run(env, &["ca", "fingerprint"]),
        run(env, &["ca", "export"]),
        run(env, &["ca", "export", target_arg]),
        run_startup(env),
    ];
    for output in &outputs {
        for fragment in expected {
            assert_failed_quietly(output, fragment);
        }
        assert_eq!(snapshot(&env.ca), before);
    }
    assert!(!target.exists(), "a failed export creates no file");
}

fn path_str(path: &Path) -> String {
    path.to_str().expect("utf8 path").to_string()
}

#[test]
fn unparsable_certificate_fails_naming_the_file() {
    let env = env();
    init_ok(&env);
    let cert = env.ca.join(CERT_FILE);
    fs::write(&cert, b"garbage \xff\xfe not a certificate").expect("tamper");
    assert_unusable_ca(&env, &[&path_str(&cert), "cannot parse"]);
}

#[test]
fn unparsable_key_fails_naming_the_file() {
    let env = env();
    init_ok(&env);
    let key = env.ca.join(KEY_FILE);
    fs::write(&key, b"garbage \xff\xfe not a key").expect("tamper");
    assert_eq!(mode(&key), 0o600);
    assert_unusable_ca(&env, &[&path_str(&key), "cannot parse"]);
}

#[test]
fn key_that_does_not_match_the_certificate_fails_naming_both_files() {
    let env = env();
    init_ok(&env);
    let other = Env {
        ca: env.root.join("other-ca"),
        root: env.root.clone(),
        _dir: tempfile::tempdir().expect("tempdir"),
    };
    init_ok(&other);
    let key = env.ca.join(KEY_FILE);
    fs::write(&key, fs::read(other.ca.join(KEY_FILE)).expect("other key")).expect("swap key");
    assert_eq!(mode(&key), 0o600);
    assert_unusable_ca(
        &env,
        &[
            &path_str(&key),
            &path_str(&env.ca.join(CERT_FILE)),
            "does not match",
        ],
    );
}

/// Replaces the CA of `env` with a self-signed CA whose validity is the given window.
fn install_ca_valid_between(
    env: &Env,
    not_before: time::OffsetDateTime,
    not_after: time::OffsetDateTime,
) {
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("params");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.not_before = not_before;
    params.not_after = not_after;
    let key_pair = rcgen::KeyPair::generate().expect("key pair");
    let cert = params.self_signed(&key_pair).expect("self sign");
    fs::write(env.ca.join(KEY_FILE), key_pair.serialize_pem()).expect("write key");
    fs::write(env.ca.join(CERT_FILE), cert.pem()).expect("write cert");
}

#[test]
fn expired_certificate_fails_naming_the_file() {
    let env = env();
    init_ok(&env);
    let now = time::OffsetDateTime::now_utc();
    install_ca_valid_between(
        &env,
        now - time::Duration::days(730),
        now - time::Duration::days(365),
    );
    assert_unusable_ca(&env, &[&path_str(&env.ca.join(CERT_FILE)), "not valid now"]);
}

#[test]
fn not_yet_valid_certificate_fails_naming_the_file() {
    let env = env();
    init_ok(&env);
    let now = time::OffsetDateTime::now_utc();
    install_ca_valid_between(
        &env,
        now + time::Duration::days(365),
        now + time::Duration::days(730),
    );
    assert_unusable_ca(&env, &[&path_str(&env.ca.join(CERT_FILE)), "not valid now"]);
}
