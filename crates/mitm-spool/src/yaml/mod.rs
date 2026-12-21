//! yaml: the first-party emitter. It writes only the YAML 1.2 subset of Requirement 5
//! criteria 1 to 5: block style, two spaces per level, double-quoted strings, plain
//! integers and booleans, and `[]` for an empty sequence. It writes no directive, tag,
//! anchor, alias, flow mapping, comment, `...` marker, or null.

pub mod scalar;

use scalar::{IntOutOfRange, check_int, write_int, write_key, write_string};

/// Spaces added for each level of nesting.
const INDENT: usize = 2;

/// One YAML value of an Element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Str(String),
    /// At most [`scalar::MAX_INT`]; build it with [`Node::int`].
    Int(u64),
    Bool(bool),
    Seq(Vec<Node>),
    Map(Vec<(&'static str, Node)>),
}

impl Node {
    /// An integer node, checked against the range of Requirement 5 criterion 5.
    pub fn int(value: u64) -> Result<Node, IntOutOfRange> {
        check_int(value).map(Node::Int)
    }
}

/// Appends one document: `---`, then the root in block style. An empty sequence is written
/// as `[]`. A root that is not a non-empty mapping writes nothing, because a document of the
/// schema is always a mapping, and a mapping with no entries cannot be written without a
/// flow mapping. For the same reason a mapping entry whose value is an empty mapping is
/// left out, which is how an absent value is written (Requirement 5 criterion 13).
pub fn write_document(root: &Node, out: &mut Vec<u8>) {
    match root {
        Node::Map(entries) if !entries.is_empty() => {
            out.extend_from_slice(b"---\n");
            write_map(entries, 0, false, out);
        }
        _ => {}
    }
}

fn pad(out: &mut Vec<u8>, indent: usize) {
    out.resize(out.len().saturating_add(indent), b' ');
}

/// Writes the entries of a mapping whose keys sit at `indent`. When `first_inline` is true
/// the cursor is already past the `- ` of a sequence item, so the first key gets no padding.
fn write_map(
    entries: &[(&'static str, Node)],
    indent: usize,
    first_inline: bool,
    out: &mut Vec<u8>,
) {
    let mut inline = first_inline;
    for (key, value) in entries {
        if matches!(value, Node::Map(inner) if inner.is_empty()) {
            continue;
        }
        if !inline {
            pad(out, indent);
        }
        inline = false;
        write_key(key, out);
        out.push(b':');
        write_value(value, indent, out);
    }
}

/// Writes the value after `key:` of a mapping entry whose key sits at `indent`.
fn write_value(value: &Node, indent: usize, out: &mut Vec<u8>) {
    let child = indent.saturating_add(INDENT);
    match value {
        Node::Map(entries) => {
            out.push(b'\n');
            write_map(entries, child, false, out);
        }
        Node::Seq(items) if items.is_empty() => out.extend_from_slice(b" []\n"),
        Node::Seq(items) => {
            out.push(b'\n');
            write_seq(items, child, out);
        }
        scalar => {
            out.push(b' ');
            write_scalar(scalar, out);
            out.push(b'\n');
        }
    }
}

/// Writes a non-empty sequence whose dashes sit at `indent`.
fn write_seq(items: &[Node], indent: usize, out: &mut Vec<u8>) {
    for item in items {
        pad(out, indent);
        out.push(b'-');
        let child = indent.saturating_add(INDENT);
        match item {
            Node::Map(entries) if entries.iter().any(|(_, v)| !is_empty_map(v)) => {
                out.push(b' ');
                write_map(entries, child, true, out);
            }
            // A mapping with nothing to write cannot be a block item, and a bare dash
            // would be null, so the item is left out.
            Node::Map(_) => {
                out.truncate(out.len().saturating_sub(indent.saturating_add(1)));
            }
            Node::Seq(inner) if inner.is_empty() => out.extend_from_slice(b" []\n"),
            Node::Seq(inner) => {
                out.push(b'\n');
                write_seq(inner, child, out);
            }
            scalar => {
                out.push(b' ');
                write_scalar(scalar, out);
                out.push(b'\n');
            }
        }
    }
}

fn is_empty_map(node: &Node) -> bool {
    matches!(node, Node::Map(entries) if entries.is_empty())
}

/// Writes a scalar node; a collection writes nothing.
fn write_scalar(node: &Node, out: &mut Vec<u8>) {
    match node {
        Node::Str(text) => write_string(text, out),
        Node::Int(value) => write_int(*value, out),
        Node::Bool(true) => out.extend_from_slice(b"true"),
        Node::Bool(false) => out.extend_from_slice(b"false"),
        Node::Seq(_) | Node::Map(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(root: &Node) -> String {
        let mut out = Vec::new();
        write_document(root, &mut out);
        String::from_utf8(out).unwrap()
    }

    fn s(text: &str) -> Node {
        Node::Str(text.to_owned())
    }

    #[test]
    fn writes_a_flat_mapping() {
        let root = Node::Map(vec![
            ("kind", s("http_exchange")),
            ("schema_version", Node::int(1).unwrap()),
            ("ok", Node::Bool(true)),
            ("done", Node::Bool(false)),
        ]);
        assert_eq!(
            doc(&root),
            "---\nkind: \"http_exchange\"\nschema_version: 1\nok: true\ndone: false\n"
        );
    }

    #[test]
    fn writes_nested_mapping_and_sequences() {
        let root = Node::Map(vec![
            (
                "request",
                Node::Map(vec![
                    ("method", s("GET")),
                    (
                        "fields",
                        Node::Seq(vec![
                            Node::Map(vec![("name", s("A")), ("value", s("1"))]),
                            Node::Map(vec![("name", s("A")), ("value", s("2"))]),
                        ]),
                    ),
                    ("trailers", Node::Seq(vec![])),
                ]),
            ),
            (
                "tags",
                Node::Seq(vec![s("x"), Node::Int(7), Node::Bool(true)]),
            ),
        ]);
        let expected = "---\n\
            request:\n\
            \x20 method: \"GET\"\n\
            \x20 fields:\n\
            \x20   - name: \"A\"\n\
            \x20     value: \"1\"\n\
            \x20   - name: \"A\"\n\
            \x20     value: \"2\"\n\
            \x20 trailers: []\n\
            tags:\n\
            \x20 - \"x\"\n\
            \x20 - 7\n\
            \x20 - true\n";
        assert_eq!(doc(&root), expected);
    }

    #[test]
    fn writes_nested_sequences() {
        let root = Node::Map(vec![(
            "rows",
            Node::Seq(vec![Node::Seq(vec![Node::Int(1)]), Node::Seq(vec![])]),
        )]);
        assert_eq!(doc(&root), "---\nrows:\n  -\n    - 1\n  - []\n");
    }

    #[test]
    fn a_nested_mapping_in_a_sequence_item_indents_by_level() {
        let root = Node::Map(vec![(
            "items",
            Node::Seq(vec![Node::Map(vec![(
                "inner",
                Node::Map(vec![("a", Node::Int(1))]),
            )])]),
        )]);
        assert_eq!(doc(&root), "---\nitems:\n  - inner:\n      a: 1\n");
    }

    #[test]
    fn strings_are_double_quoted_and_escaped_on_one_line() {
        let long = "x".repeat(10_000);
        let root = Node::Map(vec![
            ("a", s("q\"\\\n\u{2028}")),
            ("b", s(&long)),
            ("c", s("")),
        ]);
        let text = doc(&root);
        assert!(text.starts_with("---\na: \"q\\\"\\\\\\n\\L\"\nb: \""));
        assert!(text.ends_with("\"\nc: \"\"\n"));
        assert_eq!(text.lines().count(), 4);
    }

    #[test]
    fn integer_range_is_checked() {
        assert_eq!(
            Node::int(9_007_199_254_740_991),
            Ok(Node::Int(9_007_199_254_740_991))
        );
        assert!(Node::int(9_007_199_254_740_992).is_err());
        let root = Node::Map(vec![("count", Node::Int(u64::MAX))]);
        assert_eq!(doc(&root), "---\ncount: 9007199254740991\n");
    }

    #[test]
    fn a_key_that_is_not_plain_is_quoted() {
        let root = Node::Map(vec![("null", Node::Int(0)), ("Key", Node::Int(1))]);
        assert_eq!(doc(&root), "---\n\"null\": 0\n\"Key\": 1\n");
    }

    #[test]
    fn an_empty_mapping_entry_is_left_out_and_no_null_is_written() {
        let root = Node::Map(vec![
            ("a", Node::Int(1)),
            ("gone", Node::Map(vec![])),
            ("b", Node::Int(2)),
        ]);
        assert_eq!(doc(&root), "---\na: 1\nb: 2\n");
        assert_eq!(doc(&Node::Map(vec![])), "");
        assert_eq!(doc(&Node::Int(1)), "");
    }

    #[test]
    fn documents_append_in_order_and_use_no_forbidden_syntax() {
        let mut out = Vec::new();
        let one = Node::Map(vec![("a", s("x")), ("l", Node::Seq(vec![]))]);
        let two = Node::Map(vec![("b", Node::Bool(true))]);
        write_document(&one, &mut out);
        write_document(&two, &mut out);
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text, "---\na: \"x\"\nl: []\n---\nb: true\n");
        for forbidden in ["%", "!", "&", "*", "...", "#", "{", "null", "~"] {
            assert!(!text.contains(forbidden), "{forbidden}");
        }
    }
}
