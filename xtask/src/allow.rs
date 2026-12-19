//! The per-crate allow list in `policy/allowed-deps.toml`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Allowed direct dependencies of one crate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllowEntry {
    /// Normal and build dependencies.
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// Development dependencies.
    #[serde(default, rename = "dev-dependencies")]
    pub dev_dependencies: Vec<String>,
}

/// Crate name to its allowed dependencies. A crate without an entry may depend on nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct AllowList {
    pub entries: BTreeMap<String, AllowEntry>,
}

#[derive(Debug)]
pub enum AllowListError {
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
}

impl fmt::Display for AllowListError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            AllowListError::Read { path, source } => {
                write!(f, "cannot read allow list {}: {}", path.display(), source)
            }
            AllowListError::Parse { path, source } => {
                write!(f, "cannot parse allow list {}: {}", path.display(), source)
            }
        }
    }
}

impl std::error::Error for AllowListError {}

impl AllowList {
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    pub fn load(path: &Path) -> Result<Self, AllowListError> {
        let text = std::fs::read_to_string(path).map_err(|source| AllowListError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(&text).map_err(|source| AllowListError::Parse {
            path: path.to_path_buf(),
            source,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_entries_and_defaults_missing_keys() {
        let list =
            AllowList::parse("[a]\ndependencies = [\"x\"]\n[b]\ndev-dependencies = [\"y\"]\n")
                .expect("valid list");
        assert_eq!(list.entries["a"].dependencies, vec!["x".to_string()]);
        assert!(list.entries["a"].dev_dependencies.is_empty());
        assert_eq!(list.entries["b"].dev_dependencies, vec!["y".to_string()]);
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(AllowList::parse("[a]\ndepends = [\"x\"]\n").is_err());
    }

    #[test]
    fn real_policy_file_parses() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../policy/allowed-deps.toml");
        let list = AllowList::load(&path).expect("policy file loads");
        assert!(list.entries.contains_key("xtask"));
    }
}
