//! Unit tests of the strict YAML 1.2 subset reader of `tests/support/yaml12_strict.rs`: one
//! accepted example per construct, one rejected input per rejection, and every Batch_File text
//! that the emitter produces for generated Records is accepted and equals the emitted nodes.
//!
//! **Validates: Requirements 5.1, 5.3, 5.4, 5.5, 11.2**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use mitm_spool::element::{PayloadContext, to_node};
use mitm_spool::yaml::{Node, write_document};
use proptest::prelude::*;
use support::decode::YamlTree;
use support::records::any_records;
use support::yaml12_strict::parse_stream;

fn s(text: &str) -> YamlTree {
    YamlTree::Str(text.to_owned())
}

fn map(entries: Vec<(&str, YamlTree)>) -> YamlTree {
    YamlTree::Map(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

/// Parses one document that is expected to be accepted.
fn accept(input: &str) -> YamlTree {
    let mut documents = parse_stream(input.as_bytes()).unwrap();
    assert_eq!(documents.len(), 1, "one document in {input:?}");
    documents.remove(0)
}

/// Asserts that `input` is rejected at `line` with a message that contains `needle`.
fn reject(input: &str, line: usize, needle: &str) {
    reject_bytes(input.as_bytes(), line, needle);
}

fn reject_bytes(input: &[u8], line: usize, needle: &str) {
    let error = parse_stream(input).expect_err("input should be rejected");
    assert_eq!(error.line, line, "line of {error} for {input:?}");
    assert!(
        error.message.contains(needle),
        "message {:?} should contain {needle:?} for {input:?}",
        error.message
    );
}

// ---- accepted constructs ----

#[test]
fn accepts_a_mapping_with_every_scalar_kind() {
    let tree = accept("---\nname: \"v\"\ncount: 42\nzero: 0\nflag: true\noff_flag: false\n");
    assert_eq!(
        tree,
        map(vec![
            ("name", s("v")),
            ("count", YamlTree::Int(42)),
            ("zero", YamlTree::Int(0)),
            ("flag", YamlTree::Bool(true)),
            ("off_flag", YamlTree::Bool(false)),
        ])
    );
}

#[test]
fn accepts_the_largest_integer() {
    let tree = accept("---\nbig: 9007199254740991\n");
    assert_eq!(
        tree,
        map(vec![("big", YamlTree::Int(9_007_199_254_740_991))])
    );
}

#[test]
fn accepts_nested_mappings_and_sequences() {
    let tree = accept(
        "---\nouter:\n  inner:\n    a: 1\nitems:\n  - \"x\"\n  - 2\n  - true\nrows:\n  - name: \"n\"\n    value: \"v\"\n  - name: \"m\"\n    value: \"w\"\n",
    );
    assert_eq!(
        tree,
        map(vec![
            (
                "outer",
                map(vec![("inner", map(vec![("a", YamlTree::Int(1))]))])
            ),
            (
                "items",
                YamlTree::Seq(vec![s("x"), YamlTree::Int(2), YamlTree::Bool(true)])
            ),
            (
                "rows",
                YamlTree::Seq(vec![
                    map(vec![("name", s("n")), ("value", s("v"))]),
                    map(vec![("name", s("m")), ("value", s("w"))]),
                ])
            ),
        ])
    );
}

#[test]
fn accepts_an_empty_sequence_as_a_value_and_as_an_item() {
    let tree = accept("---\na: []\nb:\n  - []\n  - \"x\"\n");
    assert_eq!(
        tree,
        map(vec![
            ("a", YamlTree::Seq(vec![])),
            ("b", YamlTree::Seq(vec![YamlTree::Seq(vec![]), s("x")])),
        ])
    );
}

#[test]
fn accepts_a_nested_sequence_on_its_own_line() {
    let tree = accept("---\na:\n  -\n    - 1\n    - 2\n  - 3\n");
    assert_eq!(
        tree,
        map(vec![(
            "a",
            YamlTree::Seq(vec![
                YamlTree::Seq(vec![YamlTree::Int(1), YamlTree::Int(2)]),
                YamlTree::Int(3)
            ])
        )])
    );
}

#[test]
fn accepts_a_mapping_item_with_a_nested_block() {
    let tree = accept("---\nrows:\n  - a:\n      b: 1\n    c:\n      - 2\n");
    assert_eq!(
        tree,
        map(vec![(
            "rows",
            YamlTree::Seq(vec![map(vec![
                ("a", map(vec![("b", YamlTree::Int(1))])),
                ("c", YamlTree::Seq(vec![YamlTree::Int(2)])),
            ])])
        )])
    );
}

#[test]
fn accepts_every_escape_of_the_table() {
    let tree = accept(
        "---\ne: \"\\\"\\\\\\0\\a\\b\\t\\n\\v\\f\\r\\e\\N\\L\\P\\x7F\\x1b\\u2028\\uFEFF\\uffff\"\n",
    );
    assert_eq!(
        tree,
        map(vec![(
            "e",
            s(
                "\"\\\0\u{07}\u{08}\t\n\u{0B}\u{0C}\r\u{1B}\u{85}\u{2028}\u{2029}\u{7F}\u{1B}\u{2028}\u{FEFF}\u{FFFF}"
            )
        )])
    );
}

#[test]
fn accepts_literal_characters_outside_the_escape_list() {
    let tree = accept("---\ne: \"é 日本 \u{A0}\u{1F600} 'quoted' # not a comment\"\n");
    assert_eq!(
        tree,
        map(vec![(
            "e",
            s("é 日本 \u{A0}\u{1F600} 'quoted' # not a comment")
        )])
    );
}

#[test]
fn accepts_plain_and_double_quoted_keys() {
    let tree = accept("---\nplain_key9: 1\n\"Quoted Key\": 2\n\"yes\": 3\n\"é\": 4\n");
    assert_eq!(
        tree,
        map(vec![
            ("plain_key9", YamlTree::Int(1)),
            ("Quoted Key", YamlTree::Int(2)),
            ("yes", YamlTree::Int(3)),
            ("é", YamlTree::Int(4)),
        ])
    );
}

#[test]
fn accepts_a_key_of_64_characters() {
    let key = "k".repeat(64);
    let tree = accept(&format!("---\n{key}: 1\n"));
    assert_eq!(tree, map(vec![(key.as_str(), YamlTree::Int(1))]));
}

#[test]
fn accepts_several_documents_and_an_empty_stream() {
    let documents = parse_stream(b"---\na: 1\n---\nb: 2\n").unwrap();
    assert_eq!(
        documents,
        vec![
            map(vec![("a", YamlTree::Int(1))]),
            map(vec![("b", YamlTree::Int(2))])
        ]
    );
    assert_eq!(parse_stream(b"").unwrap(), Vec::<YamlTree>::new());
}

// ---- rejected inputs ----

#[test]
fn rejects_a_directive() {
    reject("%YAML 1.2\n---\na: 1\n", 1, "directive");
    reject("---\na: 1\n%TAG ! tag:x,2000:\n", 3, "directive");
}

#[test]
fn rejects_a_tag() {
    reject("---\na: !!str \"x\"\n", 2, "tag");
    reject("---\na:\n  - !x 1\n", 3, "tag");
}

#[test]
fn rejects_an_anchor_and_an_alias() {
    reject("---\na: &x 1\n", 2, "anchor");
    reject("---\na: 1\nb: *x\n", 3, "alias");
}

#[test]
fn rejects_flow_collections() {
    reject("---\na: {b: 1}\n", 2, "flow");
    reject("---\na: [1, 2]\n", 2, "flow");
    reject("---\na:\n  - {b: 1}\n", 3, "flow");
    reject("---\n{a: 1}\n", 2, "flow");
}

#[test]
fn rejects_null_in_every_spelling() {
    reject("---\na: null\n", 2, "null");
    reject("---\na: ~\n", 2, "null");
    reject("---\na: Null\n", 2, "null");
    reject("---\na:\nb: 1\n", 2, "null");
    reject("---\na:\n", 2, "null");
    reject("---\na:\n  -\nb: 1\n", 3, "null");
    reject("---\n", 1, "no content");
}

#[test]
fn rejects_a_comment() {
    reject("# c\n---\na: 1\n", 1, "comment");
    reject("---\n# c\na: 1\n", 2, "comment");
    reject("---\na: \"x\" # c\n", 2, "comment");
    reject("---\na: 1 # c\n", 2, "comment");
}

#[test]
fn rejects_single_quoted_plain_and_block_strings() {
    reject("---\na: 'x'\n", 2, "single-quoted");
    reject("---\na: hello\n", 2, "plain string");
    reject("---\na: |\n  x\n", 2, "block scalar");
    reject("---\na: Yes\n", 2, "plain string");
    reject("---\na: True\n", 2, "lowercase");
}

#[test]
fn rejects_an_escape_outside_the_table() {
    reject("---\na: \"\\/\"\n", 2, "table");
    reject("---\na: \"\\ \"\n", 2, "table");
    reject("---\na: \"\\_\"\n", 2, "table");
    reject("---\na: \"\\U0001F600\"\n", 2, "table");
    reject("---\na: \"\\x4\"\n", 2, "hex digits");
    reject("---\na: \"\\u12G4\"\n", 2, "hex digits");
    reject("---\na: \"\\uD800\"\n", 2, "surrogate");
    reject("---\na: \"abc\n", 2, "unterminated");
}

#[test]
fn rejects_a_character_that_must_be_escaped() {
    reject("---\na: \"\u{85}\"\n", 2, "escape");
    reject("---\na: \"\u{2028}\"\n", 2, "escape");
    reject("---\na: \"\u{FEFF}\"\n", 2, "escape");
    reject("---\na: \"\u{FFFF}\"\n", 2, "escape");
    reject("---\na: \"\u{7F}\"\n", 2, "escape");
}

#[test]
fn rejects_a_duplicate_key() {
    reject("---\na: 1\nb: 2\na: 3\n", 4, "duplicate");
    reject("---\nrows:\n  - a: 1\n    a: 2\n", 4, "duplicate");
    reject("---\na: 1\n\"a\": 2\n", 3, "duplicate");
}

#[test]
fn rejects_an_excluded_or_non_lowercase_key() {
    for key in ["y", "n", "yes", "no", "on", "off", "true", "false", "null"] {
        reject(&format!("---\n{key}: 1\n"), 2, "excluded");
    }
    reject("---\nKind: 1\n", 2, "lowercase");
    reject("---\n1a: 1\n", 2, "invalid plain key");
    reject("---\na-b: 1\n", 2, "invalid plain key");
    reject("---\n\"\": 1\n", 2, "1 to 64");
    reject("---\n'a': 1\n", 2, "single-quoted");
}

#[test]
fn rejects_a_key_longer_than_64_characters() {
    reject(&format!("---\n{}: 1\n", "k".repeat(65)), 2, "64");
    reject(&format!("---\n\"{}\": 1\n", "k".repeat(65)), 2, "64");
}

#[test]
fn rejects_a_tab() {
    reject("---\na:\t1\n", 2, "tab");
    reject("---\n\ta: 1\n", 2, "tab");
    reject("---\na: \"x\ty\"\n", 2, "tab");
}

#[test]
fn rejects_a_byte_order_mark() {
    reject_bytes(b"\xEF\xBB\xBF---\na: 1\n", 1, "byte order mark");
}

#[test]
fn rejects_invalid_utf8() {
    reject_bytes(b"---\na: \"\xFF\"\n", 2, "UTF-8");
}

#[test]
fn rejects_an_integer_out_of_range() {
    reject("---\na: 9007199254740992\n", 2, "out of range");
    reject("---\na: 18446744073709551616\n", 2, "out of range");
}

#[test]
fn rejects_signed_and_non_decimal_integers() {
    reject("---\na: -1\n", 2, "signed");
    reject("---\na: +1\n", 2, "signed");
    reject("---\na: 007\n", 2, "leading zero");
    reject("---\na: 0x1F\n", 2, "non-decimal");
    reject("---\na: 0o17\n", 2, "non-decimal");
    reject("---\na: 1.5\n", 2, "non-decimal");
    reject("---\na: 1e3\n", 2, "non-decimal");
}

#[test]
fn rejects_wrong_indentation() {
    reject("---\na:\n   b: 1\n", 3, "indentation");
    reject("---\na:\n b: 1\n", 3, "indentation");
    reject("---\na: 1\n  b: 2\n", 3, "indentation");
    reject("---\n a: 1\n", 2, "indentation");
    reject("---\na:\n- 1\n", 2, "null");
    reject("---\na:\n    - 1\n", 3, "indentation");
    reject("---\na:\n  - 1\n   - 2\n", 4, "indentation");
    reject("---\na:\n  -  1\n", 3, "dash");
    reject("---\na: \n", 2, "trailing");
}

#[test]
fn rejects_other_structure_outside_the_subset() {
    reject("---\n- 1\n", 2, "mapping");
    reject("---\na: 1\n...\n", 3, "end marker");
    reject("--- a\n", 1, "start marker");
    reject("a: 1\n", 1, "---");
    reject("---\na: 1", 2, "final line feed");
    reject("---\na: 1\n\nb: 2\n", 3, "blank");
    reject("---\na:1\n", 2, "expected `key: value`");
    reject("---\na:  1\n", 2, "more than one space");
    reject("---\na: \"x\" y\n", 2, "after the closing quote");
    reject("---\na: 1\r\n", 2, "carriage return");
    reject("---\n? a\n: 1\n", 2, "complex key");
    reject("---\na:\n  - - 1\n", 3, "plain string");
    reject("---\na:\n  -\n    b: 1\n", 4, "sequence");
}

// ---- the emitter ----

/// The tree that the emitter's text must parse to: the nodes, without the empty mappings that the
/// emitter leaves out.
fn expected(node: &Node) -> YamlTree {
    match node {
        Node::Str(text) => YamlTree::Str(text.clone()),
        Node::Int(value) => YamlTree::Int(*value),
        Node::Bool(value) => YamlTree::Bool(*value),
        Node::Seq(items) => YamlTree::Seq(
            items
                .iter()
                .filter(|item| !matches!(item, Node::Map(entries) if entries.is_empty()))
                .map(expected)
                .collect(),
        ),
        Node::Map(entries) => YamlTree::Map(
            entries
                .iter()
                .filter(|(_, value)| !matches!(value, Node::Map(inner) if inner.is_empty()))
                .map(|(key, value)| ((*key).to_owned(), expected(value)))
                .collect(),
        ),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn accepts_every_batch_file_text_the_emitter_produces(
        records in any_records(64, 1..8)
    ) {
        let context = PayloadContext { host_dir: "example.com" };
        let mut text = Vec::new();
        let mut nodes = Vec::new();
        for synthetic in &records {
            let node = to_node(&synthetic.record, &context).unwrap();
            write_document(&node, &mut text);
            nodes.push(node);
        }
        let documents = parse_stream(&text)
            .map_err(|error| TestCaseError::fail(format!("{error}")))?;
        prop_assert_eq!(documents.len(), records.len());
        for ((document, node), synthetic) in documents.iter().zip(&nodes).zip(&records) {
            prop_assert_eq!(document, &expected(node));
            prop_assert_eq!(
                document.get("kind"),
                Some(&YamlTree::Str(synthetic.record.kind().as_str().to_owned()))
            );
        }
    }
}
