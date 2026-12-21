//! The escape table of Requirement 5 criterion 4, checked over every Unicode scalar value.
//!
//! Each code point from U+0000 to U+10FFFF except the surrogates goes through `escape`. The
//! output bytes are checked against the table, and the text is parsed back by both YAML 1.2
//! readers (`saphyr` and the strict reader) to the same character. Many code points share one
//! document so the test stays fast.
//!
//! **Validates: Requirements 5.3, 5.4**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use mitm_spool::yaml::scalar::{escape, write_string};
use mitm_spool::yaml::{Node, write_document};
use support::decode::YamlTree;
use support::yaml12_saphyr;
use support::yaml12_strict;

/// Code points per document.
const CHUNK: usize = 8192;

/// The table of Requirement 5 criterion 4: the escape for each character that has one.
fn expected_escape(c: char) -> Option<String> {
    let named = match c {
        '"' => "\\\"",
        '\\' => "\\\\",
        '\0' => "\\0",
        '\u{07}' => "\\a",
        '\u{08}' => "\\b",
        '\t' => "\\t",
        '\n' => "\\n",
        '\u{0B}' => "\\v",
        '\u{0C}' => "\\f",
        '\r' => "\\r",
        '\u{1B}' => "\\e",
        '\u{85}' => "\\N",
        '\u{2028}' => "\\L",
        '\u{2029}' => "\\P",
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.to_owned());
    }
    match u32::from(c) {
        value @ (0x00..=0x1F | 0x7F..=0x9F) => Some(format!("\\x{value:02X}")),
        value @ (0xFEFF | 0xFFFE | 0xFFFF) => Some(format!("\\u{value:04X}")),
        _ => None,
    }
}

fn all_scalar_values() -> Vec<char> {
    (0..=0x0010_FFFF_u32).filter_map(char::from_u32).collect()
}

#[test]
fn escape_output_follows_the_table_for_every_code_point() {
    let mut out = Vec::new();
    for c in all_scalar_values() {
        out.clear();
        escape(c.encode_utf8(&mut [0_u8; 4]), &mut out);
        let text = std::str::from_utf8(&out).unwrap();
        match expected_escape(c) {
            Some(escaped) => assert_eq!(text, escaped, "U+{:04X}", u32::from(c)),
            None => assert_eq!(text, c.to_string(), "U+{:04X} is literal", u32::from(c)),
        }
        assert!(
            !text.contains(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}', '\u{FEFF}']),
            "U+{:04X} leaves a line break or byte order mark",
            u32::from(c)
        );
    }
}

#[test]
fn every_code_point_parses_back_with_both_readers() {
    let scalars = all_scalar_values();
    assert_eq!(scalars.len(), 0x0011_0000 - 0x800);

    for chunk in scalars.chunks(CHUNK) {
        let items: Vec<Node> = chunk.iter().map(|c| Node::Str(c.to_string())).collect();
        let mut bytes = Vec::new();
        write_document(&Node::Map(vec![("v", Node::Seq(items))]), &mut bytes);
        let text = String::from_utf8(bytes).unwrap();

        let expected = YamlTree::Map(vec![(
            "v".to_owned(),
            YamlTree::Seq(chunk.iter().map(|c| YamlTree::Str(c.to_string())).collect()),
        )]);

        let saphyr = yaml12_saphyr::parse_stream(&text).unwrap();
        assert_eq!(
            saphyr,
            vec![expected.clone()],
            "saphyr, from {:?}",
            chunk[0]
        );
        let strict = yaml12_strict::parse_stream(text.as_bytes()).unwrap();
        assert_eq!(strict, vec![expected], "strict, from {:?}", chunk[0]);
    }
}

#[test]
fn one_string_of_all_code_points_parses_back_with_both_readers() {
    let all: String = all_scalar_values().into_iter().collect();
    let mut quoted = Vec::new();
    write_string(&all, &mut quoted);
    let text = format!("---\nv: {}\n", String::from_utf8(quoted).unwrap());
    let expected = vec![YamlTree::Map(vec![("v".to_owned(), YamlTree::Str(all))])];

    assert_eq!(yaml12_saphyr::parse_stream(&text).unwrap(), expected);
    assert_eq!(
        yaml12_strict::parse_stream(text.as_bytes()).unwrap(),
        expected
    );
}
