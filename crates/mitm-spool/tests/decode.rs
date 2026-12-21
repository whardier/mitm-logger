//! Tests of the Record decoder of `tests/support/decode.rs`: `decode(encode(record)) == record`
//! for the Element that `element::to_node` builds, read back through the `saphyr` reader.
//!
//! The strict reader returns the same tree, so the decoder is checked through both readers.
//!
//! **Validates: Requirements 5.7, 5.12, 8.4**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use mitm_record::payload::Payload;
use mitm_record::record::{Record, record_identifier};
use mitm_spool::element::{PayloadContext, to_node};
use mitm_spool::layout::host_dir_name;
use mitm_spool::yaml::{Node, write_document};
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use support::decode::{DecodeError, NoSpills, SpillFile, SpillReader, YamlTree, decode_record};
use support::records::{Synthetic, any_record, session_close};
use support::{yaml12_saphyr, yaml12_strict};

/// The Inline_Payload_Limit used by the generators: small, so spilled payloads are common.
const LIMIT: usize = 64;

/// Converts the emitter's node tree to the common tree, with no text in between.
fn to_tree(node: &Node) -> YamlTree {
    match node {
        Node::Str(text) => YamlTree::Str(text.clone()),
        Node::Int(value) => YamlTree::Int(*value),
        Node::Bool(value) => YamlTree::Bool(*value),
        Node::Seq(items) => YamlTree::Seq(items.iter().map(to_tree).collect()),
        Node::Map(entries) => YamlTree::Map(
            entries
                .iter()
                .map(|(key, value)| ((*key).to_owned(), to_tree(value)))
                .collect(),
        ),
    }
}

/// The Payload_File reader of a synthetic Record: it knows each spilled payload's path.
struct Files<'a>(&'a Synthetic);

impl SpillReader for Files<'_> {
    fn read(&self, path: &str) -> Result<SpillFile, String> {
        let record = &self.0.record;
        let host_dir = host_dir_name(record.host()).map_err(|e| e.to_string())?;
        let record_id = record_identifier(record);
        for (tag, payload) in record.payloads() {
            let Payload::Spilled { spill, .. } = payload else {
                continue;
            };
            let expected = format!("ready/{host_dir}/payload/{record_id}_{}.bin", tag.as_str());
            if expected == path {
                let bytes = self.0.spill_bytes(*spill).ok_or("no bytes")?;
                return Ok(SpillFile {
                    id: *spill,
                    bytes: bytes.to_vec(),
                });
            }
        }
        Err(format!("no spilled payload at {path}"))
    }
}

fn element(record: &Record) -> Node {
    let host_dir = host_dir_name(record.host()).unwrap();
    to_node(
        record,
        &PayloadContext {
            host_dir: &host_dir,
        },
    )
    .unwrap()
}

fn text_of(node: &Node) -> String {
    let mut out = Vec::new();
    write_document(node, &mut out);
    String::from_utf8(out).unwrap()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// The decoder inverts the emitter on the node tree, for all twelve kinds.
    #[test]
    fn decode_inverts_to_node(synthetic in any_record(LIMIT)) {
        let tree = to_tree(&element(&synthetic.record));
        let decoded = decode_record(&tree, &Files(&synthetic)).unwrap();
        prop_assert_eq!(decoded, synthetic.record);
    }

    /// The decoder inverts the emitter on the YAML text, read back by `saphyr` and by the strict reader.
    #[test]
    fn decode_inverts_the_written_text(synthetic in any_record(LIMIT)) {
        let node = element(&synthetic.record);
        let documents = yaml12_saphyr::parse_stream(&text_of(&node)).unwrap();
        prop_assert_eq!(documents.len(), 1);
        let strict = yaml12_strict::parse_stream(text_of(&node).as_bytes()).unwrap();
        prop_assert_eq!(&strict, &documents);
        prop_assert_eq!(&documents[0], &to_tree(&node));
        let decoded = decode_record(&documents[0], &Files(&synthetic)).unwrap();
        prop_assert_eq!(decoded, synthetic.record);
    }
}

fn sample() -> Synthetic {
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    session_close(LIMIT)
        .new_tree(&mut runner)
        .unwrap()
        .current()
}

fn tree_of(synthetic: &Synthetic) -> YamlTree {
    to_tree(&element(&synthetic.record))
}

fn set(tree: &mut YamlTree, key: &str, value: YamlTree) {
    let YamlTree::Map(entries) = tree else {
        panic!("not a mapping");
    };
    if let Some(entry) = entries.iter_mut().find(|(name, _)| name == key) {
        entry.1 = value;
    } else {
        entries.push((key.to_owned(), value));
    }
}

fn decode_err(tree: &YamlTree) -> DecodeError {
    decode_record(tree, &NoSpills).unwrap_err()
}

#[test]
fn a_session_close_decodes() {
    let synthetic = sample();
    let decoded = decode_record(&tree_of(&synthetic), &NoSpills).unwrap();
    assert_eq!(decoded, synthetic.record);
}

#[test]
fn schema_version_other_than_one_is_refused() {
    let mut tree = tree_of(&sample());
    set(&mut tree, "schema_version", YamlTree::Int(2));
    assert!(decode_err(&tree).0.contains("schema_version"));
}

#[test]
fn an_unknown_key_is_refused() {
    let mut tree = tree_of(&sample());
    set(&mut tree, "surprise", YamlTree::Bool(true));
    assert!(decode_err(&tree).0.contains("surprise"));
}

#[test]
fn a_record_id_that_does_not_match_is_refused() {
    let mut tree = tree_of(&sample());
    set(&mut tree, "record_id", YamlTree::Str("nope".to_owned()));
    assert!(decode_err(&tree).0.contains("record_id"));
}

#[test]
fn a_host_of_invalid_utf8_comes_back_from_labelled_base64() {
    let mut synthetic = sample();
    if let Record::SessionClose(close) = &mut synthetic.record {
        close.host = mitm_ports::NormalizedHost::from_normalized(vec![0xff, b'a', 0xc0]);
    }
    let tree = tree_of(&synthetic);
    let host = tree.get("host").unwrap();
    assert_eq!(host.get("encoding"), Some(&YamlTree::Str("base64".into())));
    assert_eq!(decode_record(&tree, &NoSpills).unwrap(), synthetic.record);
}

#[test]
fn labelled_base64_of_valid_utf8_is_refused() {
    let mut tree = tree_of(&sample());
    // "aGk=" is "hi", which the emitter would have written as a plain string.
    set(
        &mut tree,
        "host",
        YamlTree::Map(vec![
            ("encoding".into(), YamlTree::Str("base64".into())),
            ("data".into(), YamlTree::Str("aGk=".into())),
        ]),
    );
    assert!(decode_err(&tree).0.contains("valid UTF-8"));
}

#[test]
fn base64_with_nonzero_padding_bits_is_refused() {
    let mut tree = tree_of(&sample());
    // "/w==" is 0xff; "/x==" has a nonzero bit in the dropped part.
    for (data, ok) in [("/w==", true), ("/x==", false), ("/w=", false)] {
        set(
            &mut tree,
            "host",
            YamlTree::Map(vec![
                ("encoding".into(), YamlTree::Str("base64".into())),
                ("data".into(), YamlTree::Str(data.into())),
            ]),
        );
        let result = decode_record(&tree, &NoSpills);
        // The decoded host changes the identifier only through the Host_Directory, which the
        // record_id does not hold, so a good host decodes.
        assert_eq!(result.is_ok(), ok, "{data}");
    }
}

/// A spilled payload with a wrong length, or a wrong path, is refused.
#[test]
fn file_payloads_check_length_and_path() {
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let mut found = None;
    for _ in 0..200 {
        let synthetic = any_record(LIMIT).new_tree(&mut runner).unwrap().current();
        if !synthetic.spills.is_empty() && matches!(synthetic.record, Record::SseEvent(_)) {
            found = Some(synthetic);
            break;
        }
    }
    let synthetic = found.expect("a spilled sse_event within 200 draws");
    let tree = tree_of(&synthetic);
    assert_eq!(
        decode_record(&tree, &Files(&synthetic)).unwrap(),
        synthetic.record
    );

    let payload = tree.get("payload").unwrap().clone();
    assert_eq!(payload.get("encoding"), Some(&YamlTree::Str("file".into())));

    let mut wrong_length = tree.clone();
    let mut changed = payload.clone();
    set(&mut changed, "length", YamlTree::Int(1));
    set(&mut wrong_length, "payload", changed);
    assert!(
        decode_record(&wrong_length, &Files(&synthetic))
            .unwrap_err()
            .0
            .contains("length")
    );

    let mut wrong_path = tree.clone();
    let mut changed = payload;
    set(
        &mut changed,
        "path",
        YamlTree::Str("ready/x/payload/y.bin".into()),
    );
    set(&mut wrong_path, "payload", changed);
    assert!(
        decode_record(&wrong_path, &Files(&synthetic))
            .unwrap_err()
            .0
            .contains("path")
    );
}
