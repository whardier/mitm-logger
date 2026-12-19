//! Integration tests that run the real `mitm-logger` binary and send it real signals.
//!
//! Requirements 3.4 and 5.4. The signal is sent with the `kill` command, so no extra
//! dependency is needed. Every child is killed on failure and every wait has a timeout.

#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(30);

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
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(error) => return Err(format!("wait failed: {error}")),
        }
    }
}

fn init_ca(home: &Path, ca_dir: &str) -> String {
    let output = command(home, &["--ca-path", ca_dir, "ca", "init"])
        .output()
        .expect("run ca init");
    assert!(output.status.success(), "ca init failed: {output:?}");
    String::from_utf8(output.stdout)
        .expect("utf8 fingerprint")
        .trim()
        .to_string()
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

fn run_and_signal(signal: &str) {
    let home = tempfile::tempdir().expect("tempdir");
    let ca_dir = home.path().join("ca");
    let ca_arg = ca_dir.to_str().expect("utf8 path");
    let fingerprint = init_ca(home.path(), ca_arg);
    assert_eq!(
        fingerprint.len(),
        64,
        "unexpected fingerprint {fingerprint}"
    );

    let mut guard = ChildGuard(
        command(home.path(), &["--ca-path", ca_arg, "run"])
            .spawn()
            .expect("spawn run"),
    );
    let stderr = guard.0.stderr.take().expect("stderr pipe");
    let lines = forward_lines(stderr);

    // Signal only after `ca loaded`: by then the signal handlers are installed.
    let deadline = Instant::now() + TIMEOUT;
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match lines.recv_timeout(left) {
            Ok(line) => {
                let loaded = line.contains("ca loaded");
                seen.push(line);
                if loaded {
                    break;
                }
            }
            Err(error) => panic!("no `ca loaded` entry ({error}); stderr so far: {seen:?}"),
        }
    }
    let entry = seen.last().expect("entry");
    assert!(
        entry.contains(&fingerprint),
        "`ca loaded` entry lacks the fingerprint {fingerprint}: {entry}"
    );

    send_signal(&guard.0, signal);
    let status = wait_with_timeout(&mut guard.0).expect("exit after signal");
    assert_eq!(
        status.code(),
        Some(0),
        "SIG{signal} exit status: {status:?}"
    );
}

#[test]
fn run_exits_zero_on_sigterm() {
    run_and_signal("TERM");
}

#[test]
fn run_exits_zero_on_sigint() {
    run_and_signal("INT");
}

#[test]
fn run_without_ca_exits_one_and_names_ca_init() {
    let home = tempfile::tempdir().expect("tempdir");
    let ca_dir = home.path().join("missing-ca");
    let ca_arg = ca_dir.to_str().expect("utf8 path");
    let mut guard = ChildGuard(
        command(home.path(), &["--ca-path", ca_arg, "run"])
            .spawn()
            .expect("spawn run"),
    );
    let stderr = guard.0.stderr.take().expect("stderr pipe");
    let lines = forward_lines(stderr);
    let status = wait_with_timeout(&mut guard.0).expect("exit without CA");
    assert_eq!(status.code(), Some(1), "exit status: {status:?}");
    let mut text = String::new();
    while let Ok(line) = lines.recv_timeout(Duration::from_secs(5)) {
        text.push_str(&line);
        text.push('\n');
    }
    assert!(
        text.contains("mitm-logger ca init"),
        "stderr does not name `mitm-logger ca init`: {text}"
    );
    assert!(!ca_dir.exists(), "run must not create the CA directory");
}
