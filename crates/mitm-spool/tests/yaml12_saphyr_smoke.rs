//! Examples for the `saphyr` reader of `support/yaml12_saphyr.rs` (task 6.3).

mod support;

use support::decode::YamlTree;
use support::yaml12_saphyr::parse_stream;

fn text(value: &str) -> YamlTree {
    YamlTree::Str(value.to_string())
}

#[test]
fn reads_a_multi_document_stream() {
    let stream = "---\nkind: \"http\"\nseq: 7\nlast: true\n---\nitems:\n  - name: \"a\"\n    value: \"b\"\n  - name: \"c\"\n    value: 9007199254740991\n";
    let trees = parse_stream(stream).expect("stream parses");
    assert_eq!(trees.len(), 2);
    assert_eq!(
        trees[0],
        YamlTree::Map(vec![
            ("kind".to_string(), text("http")),
            ("seq".to_string(), YamlTree::Int(7)),
            ("last".to_string(), YamlTree::Bool(true)),
        ])
    );
    let items = trees[1].get("items").expect("items key");
    let YamlTree::Seq(entries) = items else {
        panic!("items is not a sequence: {items:?}");
    };
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[1].get("value"),
        Some(&YamlTree::Int(9_007_199_254_740_991))
    );
}

#[test]
fn quoted_scalars_stay_strings() {
    let words = [
        "yes", "no", "y", "n", "on", "off", "true", "false", "null", "~", "0o17", "12", ".inf",
        "0x1F", "1e3", "",
    ];
    let mut stream = String::new();
    for word in words {
        stream.push_str(&format!("---\nvalue: \"{word}\"\n"));
    }
    let trees = parse_stream(&stream).expect("stream parses");
    assert_eq!(trees.len(), words.len());
    for (tree, word) in trees.iter().zip(words) {
        assert_eq!(tree.get("value"), Some(&text(word)), "word {word:?}");
    }
}

#[test]
fn escapes_decode() {
    let trees = parse_stream("---\nvalue: \"a\\n\\t\\\"\\\\\\u00e9\\x01\"\n").expect("parses");
    assert_eq!(trees[0].get("value"), Some(&text("a\n\t\"\\\u{e9}\u{1}")));
}

#[test]
fn rejects_what_the_emitter_never_writes() {
    let rejected = [
        "---\nvalue: null\n",
        "---\nvalue: ~\n",
        "---\nvalue: 1.5\n",
        "---\nvalue: -1\n",
        "---\nvalue: 9007199254740992\n",
        "---\nvalue: 99999999999999999999\n",
        "---\n12: 1\n",
        "---\na: 1\na: 2\n",
        "---\nvalue: [\n",
    ];
    for input in rejected {
        assert!(parse_stream(input).is_err(), "accepted {input:?}");
    }
}
