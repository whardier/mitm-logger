//! Policy file checks: the `git check-ignore` confirmation of `target/` and `tmp/`
//! (Requirement 1 criterion 11).

use std::path::Path;
use std::process::Command;

use crate::Context;
use crate::report::Violation;

const IGNORE_RULE: &str = "gitignore";

/// Directories that version control must ignore.
pub const IGNORED_DIRECTORIES: &[&str] = &["target/", "tmp/"];

/// Turns the exit code of `git check-ignore -q <path>` into a violation: 0 means ignored.
pub fn gitignore_violation(path: &str, exit_code: Option<i32>) -> Option<Violation> {
    match exit_code {
        Some(0) => None,
        Some(1) => Some(Violation::new(
            ".gitignore",
            IGNORE_RULE,
            format!("{path} is not ignored by git"),
        )),
        other => Some(Violation::new(
            ".gitignore",
            IGNORE_RULE,
            format!("git check-ignore {path} failed (exit {other:?})"),
        )),
    }
}

/// Runs `git check-ignore` for each directory in `paths`, from `root`.
pub fn check_gitignore(root: &Path, paths: &[&str]) -> Vec<Violation> {
    paths
        .iter()
        .filter_map(|path| {
            let output = Command::new("git")
                .args(["check-ignore", "-q", "--", path])
                .current_dir(root)
                .output();
            match output {
                Ok(output) => gitignore_violation(path, output.status.code()),
                Err(error) => Some(Violation::new(
                    ".gitignore",
                    IGNORE_RULE,
                    format!("cannot run git for {path}: {error}"),
                )),
            }
        })
        .collect()
}

/// Runs the gitignore check against the workspace.
pub fn check_policy(context: &Context) -> Vec<Violation> {
    check_gitignore(&context.root, IGNORED_DIRECTORIES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_ignore_exit_codes_map_to_violations() {
        assert!(gitignore_violation("tmp/", Some(0)).is_none());
        assert!(gitignore_violation("tmp/", Some(1)).is_some());
        assert!(gitignore_violation("tmp/", Some(128)).is_some());
        assert!(gitignore_violation("tmp/", None).is_some());
    }

    fn fixture(name: &str) -> std::path::PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root")
            .join("tmp/xtask-46/fixtures")
            .join(name);
        std::fs::create_dir_all(&dir).expect("create fixture dir");
        dir
    }

    #[test]
    fn gitignore_fixture_without_ignore_rules_is_reported() {
        let dir = fixture("gitignore");
        let init = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&dir)
            .status()
            .expect("git runs");
        assert!(init.success());
        std::fs::write(dir.join(".gitignore"), "target/\n").expect("write");
        let found = check_gitignore(&dir, IGNORED_DIRECTORIES);
        assert_eq!(found.len(), 1);
        assert!(found[0].message.contains("tmp/"));
    }

    #[test]
    fn real_workspace_passes_policy_checks() {
        let context = crate::load_context().expect("context");
        let found = check_policy(&context);
        assert!(found.is_empty(), "{found:?}");
    }
}
