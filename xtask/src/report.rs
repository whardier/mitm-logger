//! Violations and their printed form.

use std::fmt;
use std::path::PathBuf;

/// One broken rule, tied to the file that breaks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// File that breaks the rule, relative to the workspace root when possible.
    pub file: PathBuf,
    /// Short rule name, such as `path-dependency`.
    pub rule: String,
    /// What is wrong, naming the crate or dependency.
    pub message: String,
}

impl Violation {
    pub fn new(
        file: impl Into<PathBuf>,
        rule: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Violation {
            file: file.into(),
            rule: rule.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "{}: [{}] {}",
            self.file.display(),
            self.rule,
            self.message
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_names_file_rule_and_message() {
        let violation = Violation::new("crates/a/Cargo.toml", "path-dependency", "a depends on b");
        assert_eq!(
            violation.to_string(),
            "crates/a/Cargo.toml: [path-dependency] a depends on b"
        );
    }
}
