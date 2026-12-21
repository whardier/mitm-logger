//! Property tests of the YAML emitter's output.
//!
//! **Property 19: The emitter writes only the allowed YAML**
//!
//! **Validates: Requirements 5.1, 5.3, 5.4, 5.5, 5.13**

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod support;

use mitm_spool::element::{PayloadContext, to_node};
use mitm_spool::layout::host_dir_name;
use mitm_spool::yaml::scalar::escape;
use mitm_spool::yaml::write_document;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use support::decode::YamlTree;
use support::records::any_records;
use support::{yaml12_saphyr, yaml12_strict};

const CASES: u32 = 256;

/// The Inline_Payload_Limit of the generated Records: small, so large payloads stay cheap.
const LIMIT: usize = 64;

/// The largest integer that an Element may hold (Requirement 5 criterion 5).
const MAX_INT: u64 = 9_007_199_254_740_991;

/// The plain-key exclusion list of Requirement 5 criterion 5.
const EXCLUDED_KEYS: [&str; 9] = ["y", "n", "yes", "no", "on", "off", "true", "false", "null"];

/// True for a character that Requirement 5 criterion 4 requires to be written as an escape.
fn must_escape(c: char) -> bool {
    matches!(
        c,
        '"' | '\\'
            | '\u{0}'..='\u{1F}'
            | '\u{7F}'..='\u{9F}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{FEFF}'
            | '\u{FFFE}'
            | '\u{FFFF}'
    )
}

/// Checks a double-quoted scalar at the start of `text`, and returns the byte length through the
/// closing quote. Every character of the table is an escape, and only the allowed escapes occur.
fn quoted(text: &str) -> Result<usize, String> {
    let mut chars = text.char_indices();
    if chars.next().map(|(_, c)| c) != Some('"') {
        return Err("not a double-quoted scalar".into());
    }
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Ok(at + 1),
            '\\' => {
                let Some((_, e)) = chars.next() else {
                    return Err("dangling backslash".into());
                };
                let digits = match e {
                    '"' | '\\' | '0' | 'a' | 'b' | 't' | 'n' | 'v' | 'f' | 'r' | 'e' | 'N'
                    | 'L' | 'P' => 0,
                    'x' => 2,
                    'u' => 4,
                    other => return Err(format!("escape \\{other} is not allowed")),
                };
                for _ in 0..digits {
                    match chars.next() {
                        Some((_, h)) if h.is_ascii_hexdigit() => {}
                        _ => return Err("bad hexadecimal escape".into()),
                    }
                }
            }
            c if must_escape(c) => return Err(format!("U+{:04X} written literally", u32::from(c))),
            _ => {}
        }
    }
    Err("unterminated string".into())
}

/// Checks a plain key: 1 to 64 characters of `[a-z0-9_]`, starting with a letter, not excluded.
fn plain_key(key: &str) -> Result<(), String> {
    let ok = !key.is_empty()
        && key.len() <= 64
        && key.starts_with(|c: char| c.is_ascii_lowercase())
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !EXCLUDED_KEYS.contains(&key);
    if ok {
        Ok(())
    } else {
        Err(format!("plain key {key:?} is not allowed"))
    }
}

/// Checks a scalar value: a quoted string, `true`, `false`, `[]`, or an in-range plain integer.
fn scalar(text: &str) -> Result<(), String> {
    if text.starts_with('"') {
        let end = quoted(text)?;
        return if end == text.len() {
            Ok(())
        } else {
            Err("text after the closing quote".into())
        };
    }
    if matches!(text, "true" | "false" | "[]") {
        return Ok(());
    }
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let no_zero = text == "0" || !text.starts_with('0');
    let in_range = text.parse::<u64>().is_ok_and(|n| n <= MAX_INT);
    if digits && no_zero && in_range {
        Ok(())
    } else {
        Err(format!("scalar {text:?} is not allowed"))
    }
}

/// Checks one line below a `---` line: indentation by spaces, optional `- ` item markers, then a
/// scalar item, a bare `-`, or a key with its value.
fn check_line(line: &str) -> Result<(), String> {
    let mut rest = line.trim_start_matches(' ');
    let indent = line.len() - rest.len();
    if !indent.is_multiple_of(2) {
        return Err("odd indentation".into());
    }
    if rest == "-" {
        return Ok(());
    }
    if let Some(after) = rest.strip_prefix("- ") {
        rest = after;
    }
    if rest.starts_with('"') {
        let end = quoted(rest)?;
        let Some(after_key) = rest.get(end..) else {
            return Err("bad key".into());
        };
        if after_key.is_empty() {
            return Ok(());
        }
        let Some(value) = after_key.strip_prefix(':') else {
            return Err("text after a quoted string".into());
        };
        return key_value(value);
    }
    // A plain key never holds a colon, and a plain scalar never does either.
    match rest.split_once(':') {
        Some((key, value)) => {
            plain_key(key)?;
            key_value(value)
        }
        None => scalar(rest),
    }
}

/// Checks the text after the colon of a key: nothing (a nested block), or a space and a scalar.
fn key_value(value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Ok(());
    }
    match value.strip_prefix(' ') {
        Some(text) => scalar(text),
        None => Err("no space after the colon".into()),
    }
}

/// Checks that no mapping in the tree repeats a key and every key is 1 to 64 characters.
fn check_keys(tree: &YamlTree) -> Result<(), String> {
    match tree {
        YamlTree::Map(entries) => {
            for (index, (key, value)) in entries.iter().enumerate() {
                let length = key.chars().count();
                if !(1..=64).contains(&length) {
                    return Err(format!("key {key:?} has {length} characters"));
                }
                if entries[..index].iter().any(|(other, _)| other == key) {
                    return Err(format!("key {key:?} is repeated"));
                }
                check_keys(value)?;
            }
            Ok(())
        }
        YamlTree::Seq(items) => items.iter().try_for_each(check_keys),
        YamlTree::Int(n) if *n > MAX_INT => Err(format!("integer {n} is out of range")),
        _ => Ok(()),
    }
}

/// Checks the whole stream against Property 19, for `count` Elements.
fn check_stream(bytes: &[u8], count: usize) -> Result<(), String> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err("byte order mark".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|e| format!("not UTF-8: {e}"))?;
    if !text.is_empty() && !text.ends_with('\n') {
        return Err("last line has no line feed".into());
    }
    let mut documents = 0;
    let mut expect_root = false;
    for (number, line) in text.lines().enumerate() {
        let at = |message: String| format!("line {}: {message}", number + 1);
        if line == "---" {
            documents += 1;
            expect_root = true;
            continue;
        }
        if documents == 0 {
            return Err(at("content before the first `---`".into()));
        }
        if expect_root {
            // The root is a block mapping: its first line is a key at column 0.
            if line.starts_with([' ', '-']) {
                return Err(at("the document root is not a mapping".into()));
            }
            expect_root = false;
        }
        if line.starts_with(['%', '.', '#']) || line.contains('\r') {
            return Err(at("directive, end marker, comment, or CR".into()));
        }
        check_line(line).map_err(at)?;
    }
    if documents != count {
        return Err(format!("{documents} documents for {count} Records"));
    }
    let strict = yaml12_strict::parse_stream(bytes).map_err(|e| format!("strict: {e}"))?;
    let saphyr = yaml12_saphyr::parse_stream(text).map_err(|e| format!("saphyr: {e}"))?;
    if strict != saphyr {
        return Err("the two readers disagree".into());
    }
    for tree in &strict {
        if !matches!(tree, YamlTree::Map(entries) if !entries.is_empty()) {
            return Err("a document root is not a non-empty mapping".into());
        }
        check_keys(tree)?;
    }
    Ok(())
}

/// Writes the Elements of `records` as one stream.
fn write_stream(records: &[support::records::Synthetic]) -> Vec<u8> {
    let mut out = Vec::new();
    for synthetic in records {
        let host_dir = host_dir_name(synthetic.record.host()).unwrap_or_else(|_| "host".into());
        let node = to_node(
            &synthetic.record,
            &PayloadContext {
                host_dir: &host_dir,
            },
        )
        .expect("generated Records are in range");
        write_document(&node, &mut out);
    }
    out
}

/// Characters of every class that the escape table names, and arbitrary ones.
fn any_char() -> BoxedStrategy<char> {
    prop_oneof![
        3 => any::<char>(),
        3 => (0u32..0xA0).prop_map(|n| char::from_u32(n).unwrap_or('\0')),
        2 => select(vec![
            '"', '\\', '\u{2028}', '\u{2029}', '\u{FEFF}', '\u{FFFE}', '\u{FFFF}', '\u{85}',
            '\u{A0}', '\u{10000}', '\u{10FFFF}', ':', '#', ' ',
        ]),
    ]
    .boxed()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    /// Any Records written as Elements are only the allowed YAML.
    #[test]
    fn emitted_stream_is_only_the_allowed_yaml(records in any_records(LIMIT, 1..6)) {
        let bytes = write_stream(&records);
        check_stream(&bytes, records.len()).map_err(TestCaseError::fail)?;
    }

    /// For any string, `escape` followed by a double-quoted parse returns the string.
    #[test]
    fn escape_then_parse_returns_the_string(chars in vec(any_char(), 0..40)) {
        let value: String = chars.into_iter().collect();
        let mut escaped = Vec::new();
        escape(&value, &mut escaped);
        let escaped = String::from_utf8(escaped).map_err(|e| TestCaseError::fail(e.to_string()))?;
        let quoted_text = format!("\"{escaped}\"");
        prop_assert_eq!(quoted(&quoted_text), Ok(quoted_text.len()));
        let stream = format!("---\nvalue: {quoted_text}\n");
        let expected = YamlTree::Str(value);
        let strict = yaml12_strict::parse_stream(stream.as_bytes())
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let saphyr = yaml12_saphyr::parse_stream(&stream).map_err(TestCaseError::fail)?;
        prop_assert_eq!(strict[0].get("value"), Some(&expected));
        prop_assert_eq!(saphyr[0].get("value"), Some(&expected));
    }
}

#[test]
fn the_checker_rejects_what_the_emitter_never_writes() {
    let good = "---\nkind: \"a\"\ncount: 1\nflag: true\nl: []\n";
    assert_eq!(check_stream(good.as_bytes(), 1), Ok(()));
    for bad in [
        "\u{FEFF}---\nkind: \"a\"\n",
        "---\nkind: a\n",
        "---\nkind: null\n",
        "---\nkind: \"a\\q\"\n",
        "---\nkind: \"a\tb\"\n",
        "---\nkind: 01\n",
        "---\nkind: 9007199254740992\n",
        "---\nkind: {}\n",
        "---\nkind: !!str \"a\"\n",
        "---\nyes: 1\n",
        "---\nkind: \"a\"\nkind: \"b\"\n",
        "---\nkind: \"a\"\n...\n",
        "%YAML 1.2\n---\nkind: \"a\"\n",
        "---\nkind: \"a\" # c\n",
    ] {
        assert!(check_stream(bad.as_bytes(), 1).is_err(), "{bad:?}");
    }
}
