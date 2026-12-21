//! The `saphyr` reader: an independent YAML 1.2 core-schema parser, reduced to the common
//! [`YamlTree`] (Requirement 5 criterion 7, Requirement 11 criterion 2).
//!
//! `saphyr` resolves each plain scalar with the YAML 1.2 core schema and keeps quoted scalars
//! as strings, so a quoted `"12"` or `"true"` stays a string. This reader accepts only what the
//! Spool_Writer emits: strings, integers from 0 to 2^53 - 1, booleans, block sequences, and
//! mappings with string keys. A null, a float, a negative or too large integer, a non-string key,
//! or a duplicate key is an error. `saphyr` resolves tags and aliases while loading, so this
//! reader cannot see them. The strict reader rejects them (Property 19).

use saphyr::{LoadableYamlNode, ScalarOwned, YamlOwned};

use super::decode::YamlTree;

/// The largest integer a plain scalar may hold: 2^53 - 1.
const MAX_INTEGER: i64 = 9_007_199_254_740_991;

/// Parses every document of a YAML stream with `saphyr` and returns one tree per document.
pub fn parse_stream(text: &str) -> Result<Vec<YamlTree>, String> {
    let documents = YamlOwned::load_from_str(text).map_err(|error| format!("saphyr: {error}"))?;
    documents.iter().map(convert).collect()
}

fn convert(node: &YamlOwned) -> Result<YamlTree, String> {
    match node {
        YamlOwned::Value(ScalarOwned::String(text)) => Ok(YamlTree::Str(text.clone())),
        YamlOwned::Value(ScalarOwned::Integer(value)) => {
            if (0..=MAX_INTEGER).contains(value) {
                Ok(YamlTree::Int(value.unsigned_abs()))
            } else {
                Err(format!("saphyr: integer {value} is out of range"))
            }
        }
        YamlOwned::Value(ScalarOwned::Boolean(value)) => Ok(YamlTree::Bool(*value)),
        YamlOwned::Value(ScalarOwned::Null) => Err("saphyr: null is not allowed".to_string()),
        YamlOwned::Value(ScalarOwned::FloatingPoint(value)) => {
            Err(format!("saphyr: float {value} is not allowed"))
        }
        YamlOwned::Sequence(items) => items
            .iter()
            .map(convert)
            .collect::<Result<Vec<_>, _>>()
            .map(YamlTree::Seq),
        YamlOwned::Mapping(entries) => {
            let mut converted: Vec<(String, YamlTree)> = Vec::with_capacity(entries.len());
            for (key, value) in entries {
                let YamlOwned::Value(ScalarOwned::String(name)) = key else {
                    return Err(format!("saphyr: mapping key {key:?} is not a string"));
                };
                if converted.iter().any(|(existing, _)| existing == name) {
                    return Err(format!("saphyr: duplicate key {name:?}"));
                }
                converted.push((name.clone(), convert(value)?));
            }
            Ok(YamlTree::Map(converted))
        }
        other => Err(format!("saphyr: unsupported node {other:?}")),
    }
}
