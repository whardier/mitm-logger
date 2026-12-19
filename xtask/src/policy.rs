//! Policy file checks: the `deny.toml` ban list against the glossary (Requirement 2 criterion 2)
//! and the `git check-ignore` confirmation of `target/` and `tmp/` (Requirement 1 criterion 11).

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use crate::Context;
use crate::report::Violation;

const GLOSSARY_PATH: &str = ".kiro/steering/project/glossary.md";
const DENY_PATH: &str = "deny.toml";
const DENIED_MARKER: &str = "- **Denied_Crate**:";
const DENY_RULE: &str = "deny-consistency";
const IGNORE_RULE: &str = "gitignore";

/// Directories that version control must ignore.
pub const IGNORED_DIRECTORIES: &[&str] = &["target/", "tmp/"];

/// Names in backticks on the Denied_Crate line of the glossary, or `None` when the line is absent.
pub fn glossary_denied(glossary: &str) -> Option<BTreeSet<String>> {
    let line = glossary
        .lines()
        .find(|line| line.trim_start().starts_with(DENIED_MARKER))?;
    let names = line
        .split('`')
        .enumerate()
        .filter(|(index, _)| index % 2 == 1)
        .map(|(_, name)| name.to_string())
        .collect();
    Some(names)
}

/// Crate names in the `bans.deny` list of a `deny.toml` text.
pub fn deny_banned(deny: &str) -> Result<BTreeSet<String>, String> {
    let table: toml::Table = deny
        .parse()
        .map_err(|error| format!("cannot parse: {error}"))?;
    let entries = table
        .get("bans")
        .and_then(|bans| bans.get("deny"))
        .and_then(toml::Value::as_array)
        .ok_or_else(|| "no [bans] deny list".to_string())?;
    let mut names = BTreeSet::new();
    for entry in entries {
        let spec = match entry {
            toml::Value::String(name) => Some(name.as_str()),
            toml::Value::Table(table) => table
                .get("crate")
                .or_else(|| table.get("name"))
                .and_then(toml::Value::as_str),
            _ => None,
        };
        let spec = spec.ok_or_else(|| format!("unreadable deny entry: {entry}"))?;
        names.insert(spec.split('@').next().unwrap_or(spec).to_string());
    }
    Ok(names)
}

/// Compares the glossary list with the ban list in both directions.
pub fn check_deny_consistency(glossary: &str, deny: &str) -> Vec<Violation> {
    let Some(denied) = glossary_denied(glossary) else {
        return vec![Violation::new(
            GLOSSARY_PATH,
            DENY_RULE,
            "no Denied_Crate line found",
        )];
    };
    let banned = match deny_banned(deny) {
        Ok(banned) => banned,
        Err(message) => return vec![Violation::new(DENY_PATH, DENY_RULE, message)],
    };
    let mut violations = Vec::new();
    for name in denied.difference(&banned) {
        violations.push(Violation::new(
            DENY_PATH,
            DENY_RULE,
            format!("{name} is a Denied_Crate in the glossary but is not banned"),
        ));
    }
    for name in banned.difference(&denied) {
        violations.push(Violation::new(
            GLOSSARY_PATH,
            DENY_RULE,
            format!("{name} is banned in deny.toml but is not on the Denied_Crate line"),
        ));
    }
    violations
}

/// Reads the two files and runs [`check_deny_consistency`].
pub fn check_deny_files(root: &Path) -> Vec<Violation> {
    let read = |relative: &str| {
        std::fs::read_to_string(root.join(relative)).map_err(|error| {
            Violation::new(relative, DENY_RULE, format!("cannot read file: {error}"))
        })
    };
    match (read(GLOSSARY_PATH), read(DENY_PATH)) {
        (Ok(glossary), Ok(deny)) => check_deny_consistency(&glossary, &deny),
        (glossary, deny) => [glossary, deny]
            .into_iter()
            .filter_map(Result::err)
            .collect(),
    }
}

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

/// Runs the deny consistency check and the gitignore check against the workspace.
pub fn check_policy(context: &Context) -> Vec<Violation> {
    let mut violations = check_deny_files(&context.root);
    violations.extend(check_gitignore(&context.root, IGNORED_DIRECTORIES));
    violations
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLOSSARY: &str = "- **Denied_Crate**: A crate: `h2`, `hyper`, and any other library.\n";

    #[test]
    fn glossary_names_are_read_from_backticks() {
        let names = glossary_denied(GLOSSARY).expect("line present");
        assert_eq!(names.into_iter().collect::<Vec<_>>(), ["h2", "hyper"]);
    }

    #[test]
    fn matching_lists_pass() {
        let deny = "[bans]\ndeny = [{ crate = \"h2\" }, { crate = \"hyper\" }]\n";
        assert!(check_deny_consistency(GLOSSARY, deny).is_empty());
    }

    #[test]
    fn missing_and_extra_bans_are_reported() {
        let deny = "[bans]\ndeny = [{ crate = \"h2\" }, { crate = \"other\" }]\n";
        let messages: Vec<_> = check_deny_consistency(GLOSSARY, deny)
            .into_iter()
            .map(|violation| violation.message)
            .collect();
        assert_eq!(messages.len(), 2);
        assert!(messages[0].contains("hyper"));
        assert!(messages[1].contains("other"));
    }

    #[test]
    fn missing_glossary_line_is_reported() {
        let deny = "[bans]\ndeny = []\n";
        assert_eq!(check_deny_consistency("nothing", deny).len(), 1);
    }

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
    fn deny_files_fixture_with_unbanned_crate_is_reported() {
        let dir = fixture("deny");
        let glossary_dir = dir.join(".kiro/steering/project");
        std::fs::create_dir_all(&glossary_dir).expect("dir");
        std::fs::write(glossary_dir.join("glossary.md"), GLOSSARY).expect("write");
        std::fs::write(
            dir.join("deny.toml"),
            "[bans]\ndeny = [{ crate = \"h2\" }]\n",
        )
        .expect("write");
        let found = check_deny_files(&dir);
        assert_eq!(found.len(), 1);
        assert!(found[0].message.contains("hyper"));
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
