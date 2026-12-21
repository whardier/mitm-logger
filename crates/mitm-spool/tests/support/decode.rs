//! The common tree that both YAML 1.2 readers return, and (in task 6.4) the decoder from that
//! tree to a `Record`.

/// A parsed YAML value in the subset the Spool_Writer emits (Requirement 5). Mapping entries
/// keep the order in which they appear in the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YamlTree {
    /// A double-quoted string value, after unescaping.
    Str(String),
    /// A plain decimal integer from 0 to 9,007,199,254,740,991.
    Int(u64),
    /// The plain scalar `true` or `false`.
    Bool(bool),
    /// A block sequence.
    Seq(Vec<YamlTree>),
    /// A block mapping, with its key order kept.
    Map(Vec<(String, YamlTree)>),
}

impl YamlTree {
    /// Returns the value of `key` in a mapping, or `None` for another node or a missing key.
    pub fn get(&self, key: &str) -> Option<&YamlTree> {
        match self {
            YamlTree::Map(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }
}
