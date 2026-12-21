//! The strict YAML 1.2 subset reader (Requirement 5 criteria 1 to 5, Requirement 11 criterion 2).
//!
//! It shares no code with `saphyr` or with the emitter, and it accepts exactly the text that the
//! emitter in `mitm_spool::yaml` writes:
//!
//! - a stream of documents, each beginning with a `---` line, each with a non-empty block mapping
//!   as its root;
//! - block mappings and block sequences, two spaces per level, a sequence under a key indented
//!   two spaces more than the key, a mapping item written inline after `- `, and a nested
//!   sequence item written as a bare `-` followed by the sequence two spaces deeper;
//! - double-quoted scalars on one line with exactly the escape table of Requirement 5
//!   criterion 4, and with every character that the table lists written as an escape;
//! - plain decimal integers from 0 to 9,007,199,254,740,991 with no sign and no leading zero,
//!   and the plain scalars `true` and `false`;
//! - keys that are plain (`[a-z][a-z0-9_]*`, 1 to 64 characters, not `y`, `n`, `yes`, `no`, `on`,
//!   `off`, `true`, `false`, or `null`) or double-quoted (1 to 64 characters);
//! - `[]` as the one flow form, for an empty sequence (the emitter writes it, Requirement 5
//!   criterion 13).
//!
//! Everything else is an error that names the 1-based line. An empty input is a stream of zero
//! documents. Each line must end with a line feed, so a missing final line feed is an error.

use std::fmt;
use std::iter::Peekable;
use std::str::CharIndices;

use super::decode::YamlTree;

/// The largest accepted integer, 2^53 - 1.
const MAX_INT: u64 = 9_007_199_254_740_991;

/// The longest key, in characters.
const MAX_KEY_CHARS: usize = 64;

/// Words that a plain key may not be.
const EXCLUDED_KEYS: [&str; 9] = ["y", "n", "yes", "no", "on", "off", "true", "false", "null"];

/// A rejection of the input, with the 1-based line that holds the first offending byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrictError {
    /// The 1-based line number.
    pub line: usize,
    /// What is outside the subset.
    pub message: String,
}

impl fmt::Display for StrictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for StrictError {}

type Parsed<T> = Result<T, StrictError>;

fn err<T>(line: usize, message: impl Into<String>) -> Parsed<T> {
    Err(StrictError {
        line,
        message: message.into(),
    })
}

/// One line of the stream: its number, its indentation, and the text after the indentation.
#[derive(Debug, Clone, Copy)]
struct Line<'a> {
    no: usize,
    indent: usize,
    text: &'a str,
}

/// Parses a stream of YAML documents of the subset, one tree per document.
pub fn parse_stream(input: &[u8]) -> Result<Vec<YamlTree>, StrictError> {
    if input.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return err(1, "byte order mark");
    }
    let text = match std::str::from_utf8(input) {
        Ok(text) => text,
        Err(error) => {
            let valid = input.get(..error.valid_up_to()).unwrap_or_default();
            let line = valid.iter().filter(|byte| **byte == b'\n').count() + 1;
            return err(line, "invalid UTF-8");
        }
    };
    let lines = split_lines(text)?;
    let mut documents = Vec::new();
    let mut start = 0;
    while start < lines.len() {
        let Some(marker) = lines.get(start) else {
            break;
        };
        if marker.indent != 0 || marker.text != "---" {
            return err(marker.no, first_line_message(marker.text));
        }
        let body_start = start + 1;
        let end = lines
            .iter()
            .enumerate()
            .skip(body_start)
            .find(|(_, line)| line.indent == 0 && line.text == "---")
            .map_or(lines.len(), |(index, _)| index);
        let body = lines.get(body_start..end).unwrap_or_default();
        if body.is_empty() {
            return err(marker.no, "document has no content (null)");
        }
        let mut reader = Reader {
            lines: body.to_vec(),
            pos: 0,
        };
        documents.push(reader.parse_root()?);
        start = end;
    }
    Ok(documents)
}

/// The message for a line where a `---` was expected.
fn first_line_message(text: &str) -> String {
    match special(text) {
        Some(message) => message.to_owned(),
        None => "expected a `---` document start line".to_owned(),
    }
}

/// Splits the text into lines and applies the checks that need no structure.
fn split_lines(text: &str) -> Parsed<Vec<Line<'_>>> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let Some(body) = text.strip_suffix('\n') else {
        return err(text.split('\n').count(), "missing final line feed");
    };
    let mut lines = Vec::new();
    for (index, raw) in body.split('\n').enumerate() {
        let no = index + 1;
        let content = raw.trim_start_matches(' ');
        let indent = raw.len() - content.len();
        if content.is_empty() {
            return err(no, "blank line");
        }
        if content.ends_with(' ') {
            return err(no, "trailing whitespace");
        }
        for c in content.chars() {
            match c {
                '\t' => return err(no, "tab"),
                '\r' => return err(no, "carriage return"),
                c if c < ' ' => return err(no, "control character"),
                _ => {}
            }
        }
        if indent == 0 {
            if content == "..." || content.starts_with("... ") {
                return err(no, "document end marker");
            }
            if content.starts_with("---") && content != "---" {
                return err(no, "content after the document start marker");
            }
        }
        lines.push(Line {
            no,
            indent,
            text: content,
        });
    }
    Ok(lines)
}

/// The rejection for a value or key that begins with an indicator the subset never uses.
fn special(text: &str) -> Option<&'static str> {
    match text.chars().next()? {
        '%' => Some("directive"),
        '#' => Some("comment"),
        '&' => Some("anchor"),
        '*' => Some("alias"),
        '!' => Some("tag"),
        '\'' => Some("single-quoted scalar"),
        '|' | '>' => Some("block scalar"),
        '{' | '[' => Some("flow collection"),
        '?' => Some("complex key"),
        '@' | '`' => Some("reserved indicator"),
        _ => None,
    }
}

fn is_dash(text: &str) -> bool {
    text == "-" || text.starts_with("- ")
}

struct Reader<'a> {
    lines: Vec<Line<'a>>,
    pos: usize,
}

impl<'a> Reader<'a> {
    fn peek(&self) -> Option<Line<'a>> {
        self.lines.get(self.pos).copied()
    }

    /// Parses the whole body of one document: a block mapping at indentation 0.
    fn parse_root(&mut self) -> Parsed<YamlTree> {
        let Some(first) = self.peek() else {
            return err(0, "empty document");
        };
        if is_dash(first.text) {
            return err(first.no, "document root must be a mapping");
        }
        let root = self.parse_map(0)?;
        if let Some(line) = self.peek() {
            return err(line.no, "wrong indentation");
        }
        Ok(root)
    }

    fn parse_map(&mut self, indent: usize) -> Parsed<YamlTree> {
        let mut entries: Vec<(String, YamlTree)> = Vec::new();
        while let Some(line) = self.peek() {
            if line.indent < indent {
                break;
            }
            if line.indent > indent {
                return err(line.no, "wrong indentation");
            }
            if is_dash(line.text) {
                return err(line.no, "sequence item where a mapping key is expected");
            }
            let Some((key, rest)) = split_key(line.text, line.no)? else {
                return err(line.no, "expected `key: value`");
            };
            if entries.iter().any(|(name, _)| *name == key) {
                return err(line.no, format!("duplicate key `{key}`"));
            }
            self.pos += 1;
            let value = self.parse_value(line, rest)?;
            entries.push((key, value));
        }
        Ok(YamlTree::Map(entries))
    }

    /// Parses the value after `key:` of the mapping entry on `line`; `rest` is the text after the
    /// colon.
    fn parse_value(&mut self, line: Line<'a>, rest: &str) -> Parsed<YamlTree> {
        if rest.is_empty() {
            let Some(next) = self.peek().filter(|next| next.indent > line.indent) else {
                return err(line.no, "null value: nothing follows the key");
            };
            if next.indent != line.indent + 2 {
                return err(next.no, "wrong indentation");
            }
            return if is_dash(next.text) {
                self.parse_seq(next.indent)
            } else {
                self.parse_map(next.indent)
            };
        }
        let Some(scalar) = rest.strip_prefix(' ') else {
            return err(line.no, "missing space after the colon");
        };
        if scalar.starts_with(' ') {
            return err(line.no, "more than one space after the colon");
        }
        scalar_value(scalar, line.no)
    }

    fn parse_seq(&mut self, indent: usize) -> Parsed<YamlTree> {
        let mut items = Vec::new();
        while let Some(line) = self.peek() {
            if line.indent < indent {
                break;
            }
            if line.indent > indent {
                return err(line.no, "wrong indentation");
            }
            if !is_dash(line.text) {
                return err(line.no, "expected a sequence item");
            }
            if line.text == "-" {
                self.pos += 1;
                let Some(next) = self.peek().filter(|next| next.indent > indent) else {
                    return err(line.no, "null item: nothing follows the dash");
                };
                if next.indent != indent + 2 {
                    return err(next.no, "wrong indentation");
                }
                if !is_dash(next.text) {
                    return err(next.no, "a bare dash must be followed by a sequence");
                }
                items.push(self.parse_seq(next.indent)?);
                continue;
            }
            let rest = line.text.get(2..).unwrap_or_default();
            if rest.starts_with(' ') {
                return err(line.no, "more than one space after the dash");
            }
            if rest == "[]" {
                self.pos += 1;
                items.push(YamlTree::Seq(Vec::new()));
                continue;
            }
            if let Some(message) = special(rest) {
                return err(line.no, message);
            }
            if split_key(rest, line.no)?.is_some() {
                if let Some(slot) = self.lines.get_mut(self.pos) {
                    *slot = Line {
                        no: line.no,
                        indent: indent + 2,
                        text: rest,
                    };
                }
                items.push(self.parse_map(indent + 2)?);
            } else {
                self.pos += 1;
                items.push(scalar_value(rest, line.no)?);
            }
        }
        Ok(YamlTree::Seq(items))
    }
}

/// Splits `key: ...` into the key and the text after the colon. It returns `None` when the text
/// has no key, and an error when a key is malformed.
fn split_key(text: &str, no: usize) -> Parsed<Option<(String, &str)>> {
    if let Some(message) = special(text) {
        return err(no, message);
    }
    if text.starts_with('"') {
        let (key, remainder) = parse_quoted(text, no)?;
        let Some(rest) = remainder.strip_prefix(':') else {
            return Ok(None);
        };
        let length = key.chars().count();
        if length == 0 || length > MAX_KEY_CHARS {
            return err(no, "key must be 1 to 64 characters");
        }
        return Ok(Some((key, rest)));
    }
    let Some(colon) = text
        .match_indices(':')
        .map(|(index, _)| index)
        .find(|index| matches!(text.as_bytes().get(index + 1), None | Some(b' ')))
    else {
        return Ok(None);
    };
    let (key, rest) = text.split_at(colon);
    check_plain_key(key, no)?;
    Ok(Some((key.to_owned(), rest.get(1..).unwrap_or_default())))
}

fn check_plain_key(key: &str, no: usize) -> Parsed<()> {
    if EXCLUDED_KEYS.contains(&key) {
        return err(no, format!("excluded key `{key}`"));
    }
    if key.chars().any(|c| c.is_ascii_uppercase()) {
        return err(no, format!("key `{key}` is not lowercase"));
    }
    let mut chars = key.chars();
    let starts_well = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !starts_well || !rest_ok {
        return err(no, format!("invalid plain key `{key}`"));
    }
    if key.len() > MAX_KEY_CHARS {
        return err(no, "key must be 1 to 64 characters");
    }
    Ok(())
}

/// Parses a scalar value: `[]`, a double-quoted string, an integer, `true`, or `false`.
fn scalar_value(text: &str, no: usize) -> Parsed<YamlTree> {
    if text == "[]" {
        return Ok(YamlTree::Seq(Vec::new()));
    }
    if let Some(message) = special(text) {
        return err(no, message);
    }
    if text.starts_with('"') {
        let (value, remainder) = parse_quoted(text, no)?;
        if remainder.is_empty() {
            return Ok(YamlTree::Str(value));
        }
        if remainder.starts_with(" #") {
            return err(no, "comment");
        }
        return err(no, "content after the closing quote");
    }
    if text.contains(" #") {
        return err(no, "comment");
    }
    match text {
        "true" => return Ok(YamlTree::Bool(true)),
        "false" => return Ok(YamlTree::Bool(false)),
        "~" | "null" | "Null" | "NULL" => return err(no, "null"),
        _ => {}
    }
    if matches!(text.to_ascii_lowercase().as_str(), "true" | "false") {
        return err(no, "boolean must be lowercase `true` or `false`");
    }
    if text.bytes().all(|byte| byte.is_ascii_digit()) {
        if text.len() > 1 && text.starts_with('0') {
            return err(no, "integer with a leading zero");
        }
        return match text.parse::<u64>() {
            Ok(value) if value <= MAX_INT => Ok(YamlTree::Int(value)),
            _ => err(no, "integer out of range"),
        };
    }
    if let Some(digits) = text.strip_prefix(['+', '-'])
        && !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return err(no, "signed integer");
    }
    if text.starts_with(|c: char| c.is_ascii_digit()) {
        return err(no, "non-decimal integer");
    }
    err(no, "plain string value (strings must be double-quoted)")
}

/// Parses the double-quoted scalar at the start of `text`, and returns the unescaped string and
/// the text after the closing quote.
fn parse_quoted(text: &str, no: usize) -> Parsed<(String, &str)> {
    let mut chars: Peekable<CharIndices<'_>> = text.char_indices().peekable();
    chars.next();
    let mut out = String::new();
    while let Some((index, c)) = chars.next() {
        match c {
            '"' => {
                let after = text.get(index + 1..).unwrap_or_default();
                return Ok((out, after));
            }
            '\\' => {
                let Some((_, escape)) = chars.next() else {
                    break;
                };
                out.push(match escape {
                    '"' => '"',
                    '\\' => '\\',
                    '0' => '\0',
                    'a' => '\u{07}',
                    'b' => '\u{08}',
                    't' => '\t',
                    'n' => '\n',
                    'v' => '\u{0B}',
                    'f' => '\u{0C}',
                    'r' => '\r',
                    'e' => '\u{1B}',
                    'N' => '\u{85}',
                    'L' => '\u{2028}',
                    'P' => '\u{2029}',
                    'x' => hex_escape(&mut chars, 2, no)?,
                    'u' => hex_escape(&mut chars, 4, no)?,
                    other => return err(no, format!("escape `\\{other}` is not in the table")),
                });
            }
            '\u{7F}'..='\u{9F}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{FEFF}'
            | '\u{FFFE}'
            | '\u{FFFF}' => {
                return err(no, "character that must be written as an escape");
            }
            c => out.push(c),
        }
    }
    err(no, "unterminated double-quoted scalar")
}

/// Reads exactly `digits` hexadecimal digits and returns the character they name.
fn hex_escape(chars: &mut Peekable<CharIndices<'_>>, digits: usize, no: usize) -> Parsed<char> {
    let mut value = 0_u32;
    for _ in 0..digits {
        let Some(digit) = chars.next().and_then(|(_, c)| c.to_digit(16)) else {
            return err(no, "escape needs exactly the right number of hex digits");
        };
        value = value * 16 + digit;
    }
    match char::from_u32(value) {
        Some(c) => Ok(c),
        None => err(no, "escape names a surrogate"),
    }
}
