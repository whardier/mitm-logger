//! Integration tests of `--help` output and of the project's non-goals.
//!
//! Requirement 5 criterion 6 and Requirement 8 criteria 1 to 5 of the
//! foundation spec. These tests run the compiled binary.

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

/// Words that name an excluded feature (Requirement 8 criteria 2 to 5).
const EXCLUDED_WORDS: [&str; 10] = [
    "socks",
    "upstream-proxy",
    "upstream_proxy",
    "client-cert",
    "client_cert",
    "fingerprint-mirror",
    "ja3",
    "ja4",
    "http3",
    "quic",
];

/// Runs the real binary with `args`, with the config directory pointed at a
/// scratch directory so no user configuration is read.
fn run(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mitm-logger"))
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .output()
        .expect("binary runs")
}

fn help_text(home: &Path, args: &[&str]) -> String {
    let output = run(home, args);
    assert!(
        output.status.success(),
        "{args:?} exited with {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("help is UTF-8")
}

#[test]
fn help_exits_zero_and_describes_every_flag_and_subcommand() {
    let home = TempDir::new().expect("tempdir");
    let cases: [(&[&str], &[&str]); 6] = [
        (
            &["--help"],
            &[
                "--config",
                "--ca-path",
                "--log-level",
                "--log-format",
                "--help",
                "--version",
                "run",
                "ca",
            ],
        ),
        (
            &["run", "--help"],
            &["--config", "--ca-path", "--log-level", "--log-format"],
        ),
        (
            &["ca", "--help"],
            &["init", "export", "fingerprint", "--config", "--ca-path"],
        ),
        (&["ca", "init", "--help"], &["--ca-path", "--config"]),
        (
            &["ca", "export", "--help"],
            &["--format", "pem", "der", "OUTPUT_FILE", "--ca-path"],
        ),
        (&["ca", "fingerprint", "--help"], &["--ca-path", "--config"]),
    ];
    for (args, needles) in cases {
        let help = help_text(home.path(), args);
        for needle in needles {
            assert!(help.contains(needle), "{args:?} lacks {needle}:\n{help}");
        }
    }
}

#[test]
fn every_help_flag_has_a_description() {
    let home = TempDir::new().expect("tempdir");
    for args in [
        &["--help"][..],
        &["ca", "export", "--help"][..],
        &["ca", "init", "--help"][..],
    ] {
        let help = help_text(home.path(), args);
        let lines: Vec<&str> = help.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("--") || trimmed.starts_with("-h,") {
                // The description follows on the same line (short help) or on
                // the next line (long help, where the flag stands alone).
                let same_line = trimmed.split_whitespace().count() >= 3;
                let next_line = lines
                    .get(index + 1)
                    .is_some_and(|next| !next.trim().is_empty());
                assert!(
                    same_line || next_line,
                    "flag without a description in {args:?}: {line}"
                );
            }
        }
    }
}

#[test]
fn help_mentions_no_excluded_feature() {
    let home = TempDir::new().expect("tempdir");
    for args in [
        &["--help"][..],
        &["run", "--help"][..],
        &["ca", "--help"][..],
        &["ca", "init", "--help"][..],
        &["ca", "export", "--help"][..],
        &["ca", "fingerprint", "--help"][..],
    ] {
        let help = help_text(home.path(), args).to_lowercase();
        for word in EXCLUDED_WORDS {
            assert!(!help.contains(word), "{args:?} mentions {word}:\n{help}");
        }
    }
}

#[test]
fn command_line_rejects_flags_for_excluded_features() {
    let home = TempDir::new().expect("tempdir");
    for flag in [
        "--socks",
        "--socks-listen",
        "--socks5",
        "--upstream-proxy",
        "--proxy",
        "--client-cert",
        "--client-key",
        "--request-client-cert",
        "--mirror-fingerprint",
        "--tls-fingerprint",
        "--ja3",
        "--http3",
        "--quic",
    ] {
        let output = run(home.path(), &[flag, "x"]);
        assert!(!output.status.success(), "{flag} was accepted");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(flag), "{flag} not named in: {stderr}");
    }
}

#[test]
fn config_file_rejects_keys_for_excluded_features() {
    let home = TempDir::new().expect("tempdir");
    let config_path = home.path().join("config.toml");
    let ca_dir = home.path().join("ca");
    let ca_arg = ca_dir.to_str().expect("utf-8 path");
    let config_arg = config_path.to_str().expect("utf-8 path");

    let cases = [
        ("socks_listen = \"127.0.0.1:1080\"\n", "socks_listen"),
        (
            "upstream_proxy = \"http://127.0.0.1:3128\"\n",
            "upstream_proxy",
        ),
        ("client_cert = \"/c.pem\"\n", "client_cert"),
        ("mirror_fingerprint = true\n", "mirror_fingerprint"),
        ("[socks]\nlisten = \"127.0.0.1:1080\"\n", "socks"),
        ("[upstream]\nproxy = \"http://p:1\"\n", "upstream"),
        ("[tls]\nclient_cert = \"/c.pem\"\n", "tls"),
        ("[ca]\nclient_cert = \"/c.pem\"\n", "client_cert"),
        ("[log]\nfingerprint = \"ja3\"\n", "fingerprint"),
    ];
    for (contents, key) in cases {
        std::fs::write(&config_path, contents).expect("write config");
        let output = run(
            home.path(),
            &["--config", config_arg, "--ca-path", ca_arg, "ca", "init"],
        );
        assert!(!output.status.success(), "accepted: {contents}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(key), "{key} not named in: {stderr}");
    }
    assert!(
        !ca_dir.exists(),
        "a CA was created despite an invalid config"
    );
}
